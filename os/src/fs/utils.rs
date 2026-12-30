// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! Read ELF headers without setting up a temporary kernel mapping unless
//! the reader actually requests bytes beyond the first page.
use alloc::sync::Arc;
use hal::{
    addr::{VirtAddr, VirtAddrHal, VirtPageNumHal},
    constant::{Constant, ConstantsHal},
};
use segment_tree::RangeSet;
use xmas_elf::reader::Reader;

use crate::{
    mm::{vm::{KernVmSpaceHal, PageFaultAccessType}, KVMSPACE},
    sync::UPSafeCell,
};
use super::{page::page::Page, vfs::File};

struct Mapping {
    va: VirtAddr,
    mapped: RangeSet<usize>,
}

pub struct FileReader {
    file: Arc<dyn File>,
    first: Arc<Page>,
    len: usize,
    mapping: UPSafeCell<Option<Mapping>>,
}

impl FileReader {
    pub fn new(file: Arc<dyn File>) -> Result<Self, ()> {
        let inode = file.inode().map_err(|_| ())?;
        let len = inode.getattr().st_size as usize;
        if len == 0 { return Err(()); }
        let first = inode.read_page_at(0).ok_or(())?;
        Ok(Self { file, first, len, mapping: UPSafeCell::new(None) })
    }
}

impl Reader for FileReader {
    fn len(&self) -> usize { self.len }

    fn read(&self, offset: usize, len: usize) -> &[u8] {
        if len == 0 || offset > self.len || len > self.len - offset {
            return &[];
        }
        if offset + len <= Constant::PAGE_SIZE {
            // Keep the page pinned for the entire lifetime of the reader.
            return &self.first.get_slice()[offset..offset + len];
        }
        let slot = self.mapping.exclusive_access();
        if slot.is_none() {
            let Ok(va) = KVMSPACE.lock().mmap(self.file.clone()) else { return &[]; };
            *slot = Some(Mapping {
                va,
                mapped: RangeSet::new(va.floor().0..(va + self.len).ceil().0),
            });
        }
        let Mapping { va, mapped } = slot.as_mut().unwrap();
        let start = (*va + offset).floor();
        let end = (*va + offset + len).ceil();
        if !mapped.contains(start.0..end.0) {
            for vpn in start..end {
                if mapped.contains(vpn.0..vpn.0 + 1) { continue; }
                if KVMSPACE.lock().handle_page_fault(vpn.start_addr(), PageFaultAccessType::READ).is_err() {
                    return &[];
                }
                mapped.insert(vpn.0..vpn.0 + 1);
            }
        }
        unsafe { core::slice::from_raw_parts((va.0 + offset) as *const u8, len) }
    }
}

impl Drop for FileReader {
    fn drop(&mut self) {
        if let Some(mapping) = self.mapping.exclusive_access().take() {
            let _ = KVMSPACE.lock().unmap(mapping.va);
        }
    }
}
