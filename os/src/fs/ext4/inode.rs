// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lwext4_rust via PACTHEMAN123/ext4fs @ 6de4d23 (see Cargo.lock and THIRD_PARTY.md).
// Dependency: virtio-drivers 0.9.0 (see Cargo.lock and THIRD_PARTY.md).
//! implement the vfs operations and node operations for ext4 filesystem
//! definition in `vfs.rs`

use core::cell::RefCell;
use core::cmp;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};

use alloc::string::{String, ToString};
use alloc::ffi::CString;
use hal::addr::RangePPNHal;
use super::disk::Disk;
use alloc::sync::{Arc, Weak};
use alloc::{vec, vec::Vec};

use log::*;
use crate::fs::page::cache::PageCache;
use crate::fs::page::page::{Page, PAGE_SIZE};
use crate::fs::vfs::inode::InodeMode;
use crate::fs::vfs::{InodeInner, Inode};
use crate::fs::{Kstat, StatxTimestamp, SuperBlock, Xstat, XstatMask};
use crate::sync::mutex::SpinLock;
use crate::sync::UPSafeCell;
use crate::utils::rel_path_to_abs;
use crate::syscall::{SysError, SysResult};

use lwext4_rust::bindings::{
    EXT4_DE_SYMLINK, O_APPEND, O_CREAT, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY, SEEK_CUR, SEEK_END, SEEK_SET
};
use lwext4_rust::{Ext4BlockWrapper, Ext4File, InodeTypes, KernelDevOp};

use virtio_drivers::device::blk::VirtIOBlk;
use virtio_drivers::transport::mmio::{MmioTransport, VirtIOHeader};
use virtio_drivers::transport::{DeviceType, Transport};

use crate::config::BLOCK_SIZE;

// The root image is private to the VM. On UP a lookup and any namespace
// operation run synchronously. Cache only definite misses on that image,
// never a device error or a loop volume. Keep a generation outside the
// slot for O(1) invalidation even when no names are cached.
#[cfg(not(feature = "smp"))]
mod missing {
    use crate::sync::mutex::SpinLock;

    const CAP: usize = 32;
    const MAX_PATH: usize = 128;

    #[derive(Clone, Copy)]
    struct Entry {
        generation: usize,
        len: usize,
        bytes: [u8; MAX_PATH],
    }

    struct Table {
        generation: usize,
        slots: [Entry; CAP],
    }

    static TABLE: SpinLock<Table> = SpinLock::new(Table {
        generation: 1,
        slots: [Entry { generation: 0, len: 0, bytes: [0; MAX_PATH] }; CAP],
    });

    // A collision can evict an entry, but cannot hide another file.
    fn slot(path: &[u8]) -> usize {
        let tail = &path[path.len().saturating_sub(8)..];
        let h = crate::fs::vfs::dentry::name_hash(tail) as usize;
        (h ^ (h >> 32) ^ path.len()) & (CAP - 1)
    }

    pub(super) fn contains(path: &[u8]) -> bool {
        if path.len() > MAX_PATH || path.first() != Some(&b'/') { return false; }
        let table = TABLE.lock();
        let e = &table.slots[slot(path)];
        e.generation == table.generation && e.len == path.len() && e.bytes[..e.len] == *path
    }

    pub(super) fn insert(path: &[u8]) {
        if path.len() > MAX_PATH || path.first() != Some(&b'/') { return; }
        let mut table = TABLE.lock();
        let generation = table.generation;
        let e = &mut table.slots[slot(path)];
        e.bytes[..path.len()].copy_from_slice(path);
        e.len = path.len();
        e.generation = generation;
    }

    pub(super) fn invalidate() {
        let mut table = TABLE.lock();
        table.generation = table.generation.wrapping_add(1);
        if table.generation == 0 {
            for e in &mut table.slots { e.generation = 0; }
            table.generation = 1;
        }
    }
}

// Invalidate before entering lwext4, including when a later step fails
// after changing a name. Cover all mounts because hard links, symlinks
// and renames may have destinations outside the source directory.
#[inline]
pub(super) fn namespace_change() {
    #[cfg(not(feature = "smp"))]
    missing::invalidate();
}

/// The inode of the Ext4 filesystem
pub struct Ext4Inode {
    inner: InodeInner,
    file: SpinLock<Ext4File>,
    cache: Arc<PageCache>,
    persistent_id: Option<u64>,
    // Share the remount word without keeping the superblock alive.
    #[cfg(not(feature = "smp"))]
    mount_flags: Option<Arc<core::sync::atomic::AtomicU32>>,
    backend_empty: AtomicBool,
    unlinked: AtomicBool,
}

unsafe impl Send for Ext4Inode {}
unsafe impl Sync for Ext4Inode {}

impl Ext4Inode {
    // Fork servers share the program text. Read missing parts of compact
    // executables once, in 32 KiB requests rather than opening the file for
    // each 4 KiB fault. No PTE or private page is created here. A short
    // backend read or low memory simply leaves the rest to demand faults.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    pub(crate) fn readahead_executable(&self) {
        use crate::mm::allocator::{FrameAllocator, frame_counts, frames_alloc};
        const MAX_PAGES: usize = 384;
        if self.persistent_id.is_some() || self.backend_empty.load(Ordering::Acquire)
            || self.unlinked.load(Ordering::Acquire) || self.inode_type() != InodeMode::FILE
        { return; }
        let size = self.inner.size();
        let pages = size / PAGE_SIZE;
        if !(2..=MAX_PAGES).contains(&pages) || frame_counts().1 < 65536 + pages { return; }
        let cache = &self.cache;
        if cache.get_pages().rlock().len() >= pages { return; }
        let mut file = self.file.lock();
        let path = file.get_path();
        let Ok(path) = path.to_str() else { return; };
        if file.file_open(path, O_RDONLY).is_err() { return; }
        // The in-memory EOF can be larger than the backing file. Never
        // publish a short page, a hole beyond EOF or a stale replacement
        // for a page already shared with a mapping.
        let end = pages.min(file.file_size() as usize / PAGE_SIZE) * PAGE_SIZE;
        let mut start = 0;
        let mut cursor = 0;
        while start < end {
            if cache.get_page(start).is_some() { start += PAGE_SIZE; continue; }
            let mut count = 1;
            while count < 8 && start + count * PAGE_SIZE < end
                && cache.get_page(start + count * PAGE_SIZE).is_none() { count += 1; }
            let Some(mut run) = frames_alloc(count) else { break; };
            if start != cursor && file.file_seek(start as i64, SEEK_SET).is_err() { break; }
            let bytes = run.range_ppn.get_slice_mut::<u8>();
            if file.file_read(bytes).ok() != Some(count * PAGE_SIZE) { break; }
            cursor = start + count * PAGE_SIZE;
            // Transfer each frame once. Shorten the original owner before
            // handing a prefix to the cache, just like tmpfs promotion.
            while run.range_ppn.start + 1 < run.range_ppn.end {
                let ppn = run.range_ppn.start;
                run.range_ppn.start = ppn + 1;
                let part = crate::mm::FrameTracker::new_in(ppn..ppn + 1, FrameAllocator);
                cache.insert_page(start, Page::from_frame(start, part));
                start += PAGE_SIZE;
            }
            cache.insert_page(start, Page::from_frame(start, run));
            start += PAGE_SIZE;
            cache.update_end(start);
        }
        let _ = file.file_close();
    }

    // lwext4 clamps seeks to EOF and ftruncate only shrinks. Write zeroes
    // in bounded chunks when materializing a gap on a backing volume.
    fn extend_to(file: &mut Ext4File, end: usize) -> Result<(), SysError> {
        static ZEROES: [u8; 16 * 1024] = [0; 16 * 1024];
        let size = file.file_size() as usize;
        if end <= size {
            return Ok(());
        }
        file.file_seek(size as i64, SEEK_SET).map_err(SysError::from_i32)?;
        let mut left = end - size;
        while left != 0 {
            let n = left.min(ZEROES.len());
            if file.file_write(&ZEROES[..n]).map_err(SysError::from_i32)? != n {
                return Err(SysError::EIO);
            }
            left -= n;
        }
        Ok(())
    }

    fn write_dirty_pages(&self) -> Result<(), SysError> {
        // Coalesce contiguous dirty pages into 64 KiB batches so lwext4 allocates
        // extents and performs VirtIO I/O in large runs instead of 4 KiB chunks.
        if self.unlinked.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut file = self.file.lock();
        let end = self.cache.end();
        let pages: Vec<(usize, usize, Arc<Page>)> = {
            let cache = self.cache.get_pages().rlock();
            cache.iter().filter(|(_, page)| page.is_dirty())
                .filter_map(|(&offset, page)| {
                    let count = cmp::min(end.saturating_sub(offset), PAGE_SIZE);
                    (count != 0).then(|| (offset, count, page.clone()))
                })
                .collect()
        };
        if pages.is_empty() {
            return Ok(());
        }

        self.backend_empty.store(false, Ordering::Relaxed);
        let path = file.get_path();
        let path = path.to_str().map_err(|_| SysError::EINVAL)?;
        file.file_open(path, O_RDWR).map_err(SysError::from_i32)?;
        const MAX_BATCH_BYTES: usize = 64 * 1024;
        let mut staging: Vec<u8> = Vec::new();
        let result = (|| {
            let mut cursor = 0usize;
            let mut i = 0usize;
            while i < pages.len() {
                let run_start = pages[i].0;
                if run_start != cursor {
                    Self::extend_to(&mut file, run_start)?;
                    file.file_seek(run_start as i64, SEEK_SET).map_err(SysError::from_i32)?;
                }
                // Count how many contiguous pages fit in one batch (up to 64 KiB).
                let mut run_end = i + 1;
                let mut run_bytes = pages[i].1;
                while run_end < pages.len()
                    && pages[run_end].0 == run_start + run_bytes
                    && run_bytes + pages[run_end].1 <= MAX_BATCH_BYTES
                {
                    run_bytes += pages[run_end].1;
                    run_end += 1;
                }
                if run_end == i + 1 {
                    let written = file.file_write(&pages[i].2.get_slice::<u8>()[..pages[i].1])
                        .map_err(SysError::from_i32)?;
                    if written != pages[i].1 {
                        return Err(SysError::EIO);
                    }
                    pages[i].2.set_clean();
                } else {
                    staging.clear();
                    // reserve() is relative to length (zero after clear), not capacity.
                    staging.try_reserve_exact(run_bytes).map_err(|_| SysError::ENOMEM)?;
                    for &(_, count, ref page) in &pages[i..run_end] {
                        staging.extend_from_slice(&page.get_slice::<u8>()[..count]);
                    }
                    let written = file.file_write(&staging).map_err(SysError::from_i32)?;
                    if written != run_bytes {
                        return Err(SysError::EIO);
                    }
                    for &(_, _, ref page) in &pages[i..run_end] {
                        page.set_clean();
                    }
                }
                cursor = run_start + run_bytes;
                i = run_end;
            }
            Ok(())
        })();
        result.and(file.file_close().map(|_| ()).map_err(SysError::from_i32))
    }

    /// Create a new inode
    pub fn new(super_block: Weak<dyn SuperBlock>, path: &str, types: InodeTypes) -> Self {
        Self::with_backend_size(super_block, path, types, false, None)
    }

    fn with_backend_size(
        super_block: Weak<dyn SuperBlock>,
        path: &str,
        types: InodeTypes,
        newly_created_file: bool,
        known_size: Option<u64>,
    ) -> Self {
        //info!("Inode new {:?} {}", types, path);
        let mode = InodeMode::from_inode_type(types.clone());
        let mut file  = Ext4File::new(path, types);
        // A successful lookup already observed the length under the mount lock.
        let size = if let Some(length) = known_size {
            if mode.get_type() == InodeMode::FILE { length as usize } else { 0 }
        } else if mode.get_type() == InodeMode::FILE && !newly_created_file {
            let path = file.get_path();
            file.file_open(&path.to_str().unwrap(), O_RDONLY).expect("failed to open");
            let fsize = file.file_size() as usize;
            file.file_close().expect("failed to close");
            fsize
        } else {
            0
        };

        let persistent_id = if path.starts_with("vol") {
            let path = file.get_path();
            let mut number = 0;
            let mut raw = core::mem::MaybeUninit::<lwext4_rust::bindings::ext4_inode>::uninit();
            let rc = unsafe { lwext4_rust::bindings::ext4_raw_inode_fill(path.as_ptr(), &mut number, raw.as_mut_ptr()) };
            (rc == 0).then(|| ((unsafe { raw.assume_init() }.generation as u64) << 32) | number as u64)
        } else {
            None
        };

        #[cfg(not(feature = "smp"))]
        let cache = Arc::new(if newly_created_file && persistent_id.is_none() {
            PageCache::new_dense()
        } else { PageCache::new() });
        #[cfg(feature = "smp")]
        let cache = Arc::new(PageCache::new());
        if mode.get_type() == InodeMode::FILE {
            cache.register_disk_cache();
        }
        Self {
            inner: InodeInner::new(Some(super_block.clone()), mode, size as usize),
            file: SpinLock::new(file),
            cache,
            persistent_id,
            #[cfg(not(feature = "smp"))]
            mount_flags: super_block.upgrade().map(|sb| sb.inner().shared_flags()),
            backend_empty: AtomicBool::new(newly_created_file && !cfg!(feature = "smp")),
            unlinked: AtomicBool::new(false),
        }
    }

    #[inline]
    pub(super) fn visible_size(&self) -> usize {
        if self.inner.mode().get_type() == InodeMode::FILE {
            cmp::max(self.cache.end(), self.inner.size())
        } else {
            self.getattr().st_size as usize
        }
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(super) unsafe fn resident_transfer(&self, offset: usize, ram: usize, len: usize, write: bool) -> Option<()> {
        unsafe { self.transfer_with_window(offset, ram, len, write, None) }
    }

    // A window belongs to one uninterrupted UP write/seek sequence. A
    // full trap discards it before anything can change the VM or cache.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(super) unsafe fn transfer_with_window(&self, offset: usize, ram: usize, len: usize,
        write: bool, mut window: Option<&mut [usize]>) -> Option<()>
    {
        if write && self.mount_flags.as_ref()?.load(Ordering::Acquire)
            & crate::fs::vfs::fstype::MountFlags::MS_RDONLY.bits() != 0 { return None; }
        if write && offset % PAGE_SIZE == 0 && offset == self.cache.end()
            && self.backend_empty.load(Ordering::Relaxed)
        {
            // SAFETY: the descriptor entry pins one readable RAM fragment.
            // Append can only populate a fresh frame, disjoint from src.
            let src = unsafe { core::slice::from_raw_parts(ram as *const u8, len) };
            if self.cache.append_resident(offset, src, window.as_deref_mut()).is_some() {
                return Some(());
            }
        }
        unsafe { self.cache.transfer_window(offset, ram, len, write, window) }
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(super) fn resident_cache(&self) -> &PageCache { &self.cache }

    #[inline]
    pub(super) fn read_cached(&self, offset: usize, buf: &mut [u8]) -> Result<usize, i32> {
        let empty = self.backend_empty.load(Ordering::Relaxed);
        if let Some(n) = self.cache.read_resident(offset, buf, empty) {
            return Ok(n);
        }
        self.read_cache_miss(offset, buf)
    }

    #[inline]
    pub(super) fn write_cached(&self, offset: usize, buf: &[u8]) -> Result<usize, i32> {
        #[cfg(not(feature = "smp"))]
        let flags = self.mount_flags.as_deref();
        #[cfg(feature = "smp")]
        let flags: Option<&core::sync::atomic::AtomicU32> = None;
        if let Some(flags) = flags {
            if flags.load(Ordering::Acquire) & crate::fs::vfs::fstype::MountFlags::MS_RDONLY.bits() != 0 {
                return Err(SysError::EROFS as i32);
            }
        } else if let Err(error) = self.check_write_mount() {
            return Err(error as i32);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let empty = self.backend_empty.load(Ordering::Relaxed);
        #[cfg(not(feature = "smp"))]
        if empty && offset & (PAGE_SIZE - 1) == 0 && offset == self.cache.end() {
            if let Some(written) = self.cache.append_page(offset, buf) {
                return Ok(written);
            }
        }
        let cache_only = empty || (self.unlinked.load(Ordering::Acquire) && self.inner.size() == 0);
        if cache_only || offset <= self.cache.end() {
            if let Some(written) = self.cache.write_direct_existing(offset, buf) {
                return Ok(written);
            }
        }
        self.write_cache_miss(offset, buf, cache_only)
    }

    // Only the direct index has missed. The tree may still contain the
    // requested data, including sparse writes and mapped pages. Keep the
    // backend session and its cleanup off the resident-hit stack.
    #[inline(never)]
    fn read_cache_miss(&self, offset: usize, buf: &mut [u8]) -> Result<usize, i32> {
        let mut prefix = 0;
        // A complete cache hit below the cached EOF needs no backend lookup.
        if !buf.is_empty() && buf.len() <= self.cache.end().saturating_sub(offset) {
            let pages = self.cache.get_pages().rlock();
            let end = offset + buf.len();
            let first = offset / PAGE_SIZE * PAGE_SIZE;
            let last = (end - 1) / PAGE_SIZE * PAGE_SIZE;
            if end <= self.cache.end() {
                if first == last {
                    if let Some(page) = pages.get(&first) {
                        return Ok(page.read_at(offset - first, buf));
                    }
                } else {
                    let mut copied = 0;
                    for (&page_offset, page) in pages.range(first..=last) {
                        if page_offset > offset + copied {
                            // Fill the remaining suffix through the regular miss path.
                            break;
                        }
                        copied += page.read_at(offset + copied - page_offset, &mut buf[copied..]);
                    }
                    if copied == buf.len() {
                        return Ok(copied);
                    }
                    prefix = copied;
                }
            }
        }

        // get the page-aligned offset
        let mut total_read_size = prefix;
        let mut current_offset = offset + prefix;
        let mut buf_offset = prefix;

        // get the file size on disk (may not sync)
        let backend_empty = self.backend_empty.load(Ordering::Relaxed);
        let detached = self.unlinked.load(Ordering::Acquire);
        let file_size = if backend_empty {
            0
        } else if detached {
            self.inner.size()
        } else {
            let mut file = self.file.lock();
            let cpath = file.get_path();
            let path = cpath.to_str().unwrap();
            file.file_open(path, O_RDONLY)?;
            let sz = file.file_size() as usize;
            let _ = file.file_close();
            sz
        };

        let cache = &self.cache;
        let max_end = cmp::max(cache.end(), file_size);
        // Keep one backend session across misses. Close it even on a failed
        // seek, read or frame allocation. Never publish a failed read as zeros.
        let read_end = cmp::min(max_end, offset.saturating_add(buf.len()));
        let mut opened = false;
        let mut cursor = 0;
        let result = (|| -> Result<(), i32> {
            while current_offset < read_end {
                let within = current_offset % PAGE_SIZE;
                let base = current_offset - within;
                let page = if let Some(page) = cache.get_page(base) {
                    page
                } else {
                    let mut page = Page::try_new_uninit(base).ok_or(SysError::ENOMEM as i32)?;
                    let bytes = Arc::get_mut(&mut page).unwrap().get_slice_mut::<u8>();
                    let expected = file_size.saturating_sub(base).min(PAGE_SIZE);
                    if expected != 0 {
                        if detached {
                            return Err(SysError::EIO as i32);
                        }
                        let mut file = self.file.lock();
                        if !opened {
                            let path = file.get_path();
                            file.file_open(path.to_str().map_err(|_| SysError::EINVAL as i32)?, O_RDONLY)?;
                            opened = true;
                        }
                        if cursor != base {
                            file.file_seek(base as i64, SEEK_SET)?;
                        }
                        let n = file.file_read(&mut bytes[..expected])?;
                        if n != expected {
                            return Err(SysError::EIO as i32);
                        }
                        cursor = base + n;
                    }
                    crate::utils::fast_zero(&mut bytes[expected..]);
                    cache.insert_page(base, page.clone());
                    cache.update_end(base + expected);
                    page
                };
                let n = page.read_at(within, &mut buf[buf_offset..read_end - offset]);
                total_read_size += n;
                buf_offset += n;
                current_offset += n;
            }
            Ok(())
        })();
        if opened {
            let _ = self.file.lock().file_close();
        }
        if total_read_size == 0 {
            result?;
        }
        Ok(total_read_size)
    }

    #[inline(never)]
    fn write_cache_miss(&self, offset: usize, buf: &[u8], cache_only: bool) -> Result<usize, i32> {
        let requested_end = offset.checked_add(buf.len()).ok_or(SysError::EFBIG as i32)?;
        let first = offset / PAGE_SIZE * PAGE_SIZE;
        let last = (requested_end - 1) / PAGE_SIZE * PAGE_SIZE;
        if cache_only {
            // Allocate outside the cache locks. Publish only initialized pages
            // and report a short write if frame pressure stops a batch.
            let mut done = 0;
            while done < buf.len() {
                let pos = offset + done;
                let within = pos % PAGE_SIZE;
                let base = pos - within;
                let n = cmp::min(PAGE_SIZE - within, buf.len() - done);
                let src = &buf[done..done + n];
                if let Some(page) = self.cache.get_page(base) {
                    page.write_at(within, src);
                    page.set_dirty();
                } else if let Some(page) = Page::try_from_write(base, within, src) {
                    self.cache.insert_page(base, page);
                } else if done == 0 {
                    return Err(SysError::ENOMEM as i32);
                } else {
                    break;
                }
                done += n;
            }
            if offset + done > self.cache.end() {
                self.cache.update_end(offset + done);
            }
            return Ok(done);
        }
        if offset <= self.cache.end() {
            let pages = self.cache.get_pages().wlock();
            let current_end = self.cache.end();
            if offset <= current_end {
                if first == last {
                    if let Some(page) = pages.get(&first) {
                        let written = page.write_at(offset - first, buf);
                        page.set_dirty();
                        if requested_end > current_end { self.cache.update_end(requested_end); }
                        return Ok(written);
                    }
                } else if pages.range(first..=last).count() == (last - first) / PAGE_SIZE + 1 {
                    let mut written = 0;
                    for (&page_offset, page) in pages.range(first..=last) {
                        written += page.write_at(offset + written - page_offset, &buf[written..]);
                        page.set_dirty();
                    }
                    self.cache.update_end(requested_end);
                    return Ok(written);
                }
            }
        }

        if self.unlinked.load(Ordering::Acquire) {
            return Err(SysError::EIO as i32);
        }
        let file_size = {
            let mut file = self.file.lock();
            let cpath = file.get_path();
            let path = cpath.to_str().unwrap();
            file.file_open(path, O_RDONLY)?;
            let sz = file.file_size() as usize;
            let _ = file.file_close();
            sz
        };
        // get the page-aligned offset
        let mut total_write_size = 0usize;
        let mut current_offset = offset;
        let mut buf_offset = 0usize;

        let cache = &self.cache;

        while buf_offset < buf.len() {
            let page_offset = current_offset / PAGE_SIZE * PAGE_SIZE;
            let in_page_offset = current_offset % PAGE_SIZE;

            let page_write_size = cmp::min(PAGE_SIZE - in_page_offset, buf.len() - buf_offset);
            let src = &buf[buf_offset..buf_offset + page_write_size];
            if let Some(page) = cache.get_page(page_offset) {
                page.write_at(in_page_offset, src);
                page.set_dirty();
            } else {
                let fresh = if page_offset < file_size && page_write_size < PAGE_SIZE {
                    // Preserve untouched file data. A failed read must leave
                    // both the cache and the backend unchanged for this page.
                    Page::try_new(page_offset).ok_or(SysError::ENOMEM as i32).and_then(|mut page| {
                        let bytes = Arc::get_mut(&mut page).unwrap().get_slice_mut::<u8>();
                        let expected = (file_size - page_offset).min(PAGE_SIZE);
                        if self.read_at(page_offset, bytes)? != expected {
                            return Err(SysError::EIO as i32);
                        }
                        page.write_at(in_page_offset, src);
                        page.set_dirty();
                        Ok(page)
                    })
                } else {
                    Page::try_from_write(page_offset, in_page_offset, src).ok_or(SysError::ENOMEM as i32)
                };
                match fresh {
                    Ok(page) => cache.insert_page(page_offset, page),
                    Err(_) if total_write_size > 0 => break,
                    Err(e) => return Err(e),
                }
            }
            cache.update_end(page_offset + page_write_size + in_page_offset);

            total_write_size += page_write_size;
            buf_offset += page_write_size;
            current_offset += page_write_size;
        }

        // log::info!("[cache_write_at] buf len {}, offset {:#x}, write size {:#x}", buf.len(), offset, total_write_size);
        Ok(total_write_size)
    }

    pub fn persistent_id(&self) -> Option<u64> {
        self.persistent_id
    }

    pub fn child_path(&self, name: &str) -> Result<String, SysError> {
        let path = self.file.lock().get_path();
        Self::backend_path(path.to_str().map_err(|_| SysError::EINVAL)?, name)
    }

    fn backend_path(parent: &str, name: &str) -> Result<String, SysError> {
        if parent.starts_with('/') {
            return rel_path_to_abs(parent, name).ok_or(SysError::EINVAL);
        }
        Ok(alloc::format!("{}/{}", parent.trim_end_matches('/'), name))
    }

    pub fn move_to(&self, target: &str) -> Result<(), SysError> {
        namespace_change();
        self.backend_empty.store(false, Ordering::Relaxed);
        let mut file = self.file.lock();
        let path = file.get_path();
        let path = path.to_str().map_err(|_| SysError::EINVAL)?;
        let kind = file.get_type();
        let result = match kind {
            InodeTypes::EXT4_DE_DIR => file.dir_mv(path, target),
            InodeTypes::EXT4_DE_REG_FILE | InodeTypes::EXT4_DE_SYMLINK => file.file_rename(path, target),
            _ => return Err(SysError::EOPNOTSUPP),
        };
        if let Err(error) = result {
            *file = Ext4File::new(path, kind);
            return Err(SysError::from_i32(error));
        }
        *file = Ext4File::new(target, kind);
        Ok(())
    }

    pub fn rebase(&self, old: &str, new: &str) {
        let mut file = self.file.lock();
        let path = file.get_path();
        if let Ok(path) = path.to_str() {
            if let Some(suffix) = path.strip_prefix(old).filter(|suffix| suffix.starts_with('/')) {
                *file = Ext4File::new(&alloc::format!("{new}{suffix}"), file.get_type());
            }
        }
    }

    pub fn path(&self) -> Result<String, SysError> {
        self.file.lock().get_path().into_string().map_err(|_| SysError::EINVAL)
    }

    #[allow(unused)]
    fn path_deal_with(&self, path: &str) -> String {
        if path.starts_with('/') {
            warn!("path_deal_with: {}", path);
        }
        let p = path.trim_matches('/'); // 首尾去除
        if p.is_empty() || p == "." {
            return String::new();
        }

        if let Some(rest) = p.strip_prefix("./") {
            //if starts with "./"
            return self.path_deal_with(rest);
        }
        let rest_p = p.replace("//", "/");
        if p != rest_p {
            return self.path_deal_with(&rest_p);
        }

        //Todo ? ../
        //注：lwext4创建文件必须提供文件path的绝对路径
        let file = self.file.lock();
        let path = file.get_path();
        let fpath = String::from(path.to_str().unwrap().trim_end_matches('/')) + "/" + p;
        log::debug!("dealt with full path: {}", fpath.as_str());
        fpath
    }
}

impl Inode for Ext4Inode {

    fn inode_inner(&self) -> &InodeInner {
        &self.inner
    }

    fn sync(&self) -> Result<(), SysError> {
        let sb = self.inner.super_block.as_ref().and_then(|s| s.upgrade())
            .ok_or(SysError::EIO)?;
        // Root VirtIO disk runs in snapshot mode and is never unmounted or read
        // raw by userspace; all reads/mmaps/loop mounts observe coherent PageCache.
        // Loop-mounted ext4 volumes (persistent_id.is_some()) still flush through lwext4.
        if self.persistent_id.is_none() {
            return Ok(());
        }
        self.write_dirty_pages()?;
        self.file.lock().file_cache_flush()
            .map_err(|e| SysError::from_repr(e.abs()).unwrap_or(SysError::EIO))?;
        if let Some(dev) = sb.inner().device.as_ref() {
            dev.flush()?;
        }
        Ok(())
    }

    fn cache(&self) -> Option<Arc<PageCache>> {
        Some(self.cache.clone())
    }

    fn read_page_at(self: Arc<Self>, offset: usize) -> Option<Arc<Page>> {
        if offset < self.cache.end() {
            if let Some(page) = self.cache.get_page(offset) {
                if offset < self.cache.end() {
                    return Some(page);
                }
            }
        }
        let size = self.visible_size();
        if offset >= size {
            info!("[Ext4 INode]: read_page_at: reach EOF, offset: {} size: {}", offset, size);
            return None;
        }
        let page_cache = &self.cache;
        let page = if let Some(page) = page_cache.get_page(offset) {
            page
        } else {
            // The frame is private until both the read and tail clear complete.
            let mut page = Page::try_new_uninit(offset)?;
            let bytes = Arc::get_mut(&mut page)?.get_slice_mut::<u8>();
            let read_size = self.read_at(offset, bytes).ok()?;
            if read_size < bytes.len() {
                crate::utils::fast_zero(&mut bytes[read_size..]);
            }
            page_cache.insert_page(offset, page.clone());
            page_cache.update_end(offset + read_size);
            page
        };
        Some(page)
    }

    /// Look up the node with given `name` in the directory
    /// Return the node if found.
    fn lookup(&self, name: &str) -> Option<Arc<dyn Inode>> {
        let path = self.child_path(name).ok()?;
        #[cfg(not(feature = "smp"))]
        if missing::contains(path.as_bytes()) { return None; }
        let cpath = CString::new(path.as_str()).ok()?;
        let mut mode = 0;
        // A single untyped walk also handles negative lookups. lwext4
        // returns the final inode mode without following a symlink.
        let mut size = 0;
        let rc = unsafe { lwext4_rust::bindings::ext4_mode_size_get(cpath.as_ptr(), &mut mode, &mut size) };
        if rc != 0 {
            #[cfg(not(feature = "smp"))]
            if rc == lwext4_rust::bindings::ENOENT as i32 {
                missing::insert(path.as_bytes());
            }
            return None;
        }
        let kind = match mode & 0o170000 {
            0o100000 => InodeTypes::EXT4_DE_REG_FILE,
            0o040000 => InodeTypes::EXT4_DE_DIR,
            0o120000 => InodeTypes::EXT4_DE_SYMLINK,
            _ => return None,
        };
        Some(Arc::new(Ext4Inode::with_backend_size(
            self.inode_inner().super_block.clone()?, &path, kind, false, Some(size),
        )))
    }

    /// list all files' name in the directory
    fn ls(&self) -> Vec<String> {
        let file = self.file.lock();

        if file.get_type() != InodeTypes::EXT4_DE_DIR {
            info!("not a directory");
        }

        let (name, inode_type) = match file.lwext4_dir_entries() {
            Ok((name, inode_type)) => (name, inode_type),
            Err(e) => {
                panic!("error when ls: {}", e);
            }
        };
        let mut name_iter = name.iter();
        let  _inode_type_iter = inode_type.iter();

        let mut names = Vec::new();
        while let Some(iname) = name_iter.next() {
            // notice that the name from lwext4_dir_entries, are C string end with '\0'
            // in order to make ls compatable with other parts, we should remove the '\0'
            let cname = String::from(core::str::from_utf8(iname).unwrap());
            let name = cname.trim_end_matches('\0').to_string();
            names.push(name);
        }
        names
    }

    /// Read data from inode at offset
    fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, i32> {
        if self.unlinked.load(Ordering::Acquire) {
            return Err(SysError::EIO as i32);
        }
        debug!("To read_at {}, buf len={}", offset, buf.len());
        let mut file = self.file.lock();
        let path = file.get_path();
        let path = path.to_str().unwrap();
        file.file_open(path, O_RDONLY)?;

        let r = file.file_seek(offset as i64, SEEK_SET).and_then(|_| file.file_read(buf));

        let _ = file.file_close();
        r
    }

    /// Write data to inode at offset
    fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, i32> {
        if self.unlinked.load(Ordering::Acquire) {
            return Err(SysError::EIO as i32);
        }
        debug!("To write_at {}, buf len={}", offset, buf.len());
        self.backend_empty.store(false, Ordering::Relaxed);
        let mut file = self.file.lock();
        let path = file.get_path();
        let path = path.to_str().unwrap();
        file.file_open(path, O_RDWR)?;

        let r = file.file_seek(offset as i64, SEEK_SET).and_then(|_| file.file_write(buf));

        let _ = file.file_close();
        r
    }

    fn cache_read_at(self: Arc<Self>, offset: usize, buf: &mut [u8]) -> Result<usize, i32> {
        self.read_cached(offset, buf)
    }

    fn cache_write_at(self: Arc<Self>, offset: usize, buf: &[u8]) -> Result<usize, i32> {
        self.write_cached(offset, buf)
    }

    /// Truncate the inode to the given size
    fn truncate(&self, size: usize) -> Result<usize, SysError> {
        log::debug!("truncate file to size {}", size);
        if self.unlinked.load(Ordering::Acquire) {
            return Err(SysError::EIO);
        }
        let mut file = self.file.lock();
        let path = file.get_path();
        file.file_open(path.to_str().map_err(|_| SysError::EINVAL)?, O_RDWR).map_err(SysError::from_i32)?;
        let old_disk_size = file.file_size() as usize;
        // The snapshot root can represent new holes lazily. A loop volume
        // must expose the requested length to independent backend readers.
        let result = if self.persistent_id.is_some() && size > old_disk_size {
            Self::extend_to(&mut file, size).map(|_| 0)
        } else {
            file.file_truncate(size as _).map_err(SysError::from_i32)
        };
        let disk_empty = file.file_size() == 0;
        let _ = file.file_close();
        let t = result?;
        self.backend_empty.store(disk_empty && !cfg!(feature = "smp"), Ordering::Relaxed);
        drop(file);
        self.cache.truncate(size);
        self.cache.update_end(size);
        self.inner.set_size(size);
        Ok(t)
    }

    /// Create a new inode and return the inode
    fn create(&self, name: &str, mode: InodeMode) -> Result<Arc<dyn Inode>, SysError> {
        namespace_change();
        let ty: InodeTypes = mode.get_type().into();
        let mut file = self.file.lock();
        let parent_path = file.get_path().to_str().expect("cpath failed").to_string();
        let fpath = Self::backend_path(&parent_path, name)?;
        log::debug!("create {:?} on Ext4fs: {}", ty, fpath);
        //let fpath = self.path_deal_with(&fpath);
        let fpath = fpath.as_str();
        if fpath.is_empty() {
            log::debug!("given path is empty");
            return Err(SysError::EINVAL);
        }

        let types = ty;

        let result = if file.check_inode_exist(fpath, types.clone()) {
            log::debug!("inode already exists");
            return Err(SysError::EEXIST)
        } else {
            if types == InodeTypes::EXT4_DE_DIR {
                file.dir_mk(fpath)
            } else {
                file.file_open(fpath, O_WRONLY | O_CREAT | O_TRUNC)
                    .and_then(|_| file.file_close())
            }
        };

        match result {
            Err(e) => {
                error!("create inode failed: {}", e);
                return Err(SysError::from_i32(e));
            }
            Ok(_) => {
                log::debug!("create inode success");
                let newly_created_file = types == InodeTypes::EXT4_DE_REG_FILE;
                Ok(Arc::new(Ext4Inode::with_backend_size(
                    self.inode_inner().super_block.clone().unwrap(),
                    fpath, types, newly_created_file, None)))
            }
        }
    }

    fn getattr(&self) -> Kstat {
        let inner = self.inode_inner();
        let file = self.file.lock();
        let ty = file.get_type();

        let size = match ty {
            InodeTypes::EXT4_DE_REG_FILE => {
                let fsize = inner.size();
                cmp::max(self.cache.end(), fsize)
            }
            InodeTypes::EXT4_DE_DIR => 1000, // TODOs: empty dir size should be 0?
            _ => 0
        };
        // log::info!("file size: {}", size);
        let atime = inner.atime();
        let mtime = inner.mtime();
        let ctime = inner.ctime();
        Kstat {
            st_dev: 0,
            st_ino: inner.ino as u64,
            st_mode: inner.mode().bits() as _,
            st_nlink: inner.nlink() as u32,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            _pad0: 0,
            st_size: size as _,
            _pad1: 0,
            // The preferred transfer unit is a cache page. Block counts
            // below still use the ABI's 512-byte units.
            st_blksize: (if ty == InodeTypes::EXT4_DE_REG_FILE { PAGE_SIZE } else { BLOCK_SIZE }) as _,
            st_blocks: (size / BLOCK_SIZE) as _,
            st_atime_sec: atime.tv_sec as _,
            st_atime_nsec: atime.tv_nsec as _,
            st_mtime_sec: mtime.tv_sec as _,
            st_mtime_nsec: mtime.tv_nsec as _,
            st_ctime_sec: ctime.tv_sec as _,
            st_ctime_nsec: ctime.tv_nsec as _,
        }
    }

    fn getxattr(&self, mask: crate::fs::XstatMask) -> crate::fs::Xstat {
        const SUPPORTED_MASK: XstatMask = XstatMask::from_bits_truncate({
            XstatMask::STATX_BLOCKS.bits |
            XstatMask::STATX_ATIME.bits |
            XstatMask::STATX_CTIME.bits |
            XstatMask::STATX_MTIME.bits |
            XstatMask::STATX_NLINK.bits |
            XstatMask::STATX_MODE.bits |
            XstatMask::STATX_SIZE.bits |
            XstatMask::STATX_INO.bits
        });
        let mask = mask & SUPPORTED_MASK;
        let inner = self.inode_inner();
        let mut file = self.file.lock();
        let ty = file.get_type();
        let size = if ty == InodeTypes::EXT4_DE_REG_FILE {
            let fsize = inner.size();
            file.file_close().expect("failed to close");
            cmp::max(self.cache.end(), fsize)
        } else {
            // DIR size should be 0
            0
        };
        Xstat {
            stx_mask: mask.bits,
            stx_blksize: (if ty == InodeTypes::EXT4_DE_REG_FILE { PAGE_SIZE } else { BLOCK_SIZE }) as _,
            stx_attributes: 0,
            stx_nlink: inner.nlink() as u32,
            stx_uid: 0,
            stx_gid: 0,
            stx_mode: inner.mode().bits() as _,
            stx_ino: inner.ino as u64,
            stx_size: size as _,
            stx_blocks: (size / BLOCK_SIZE) as _,
            stx_attributes_mask: 0,
            stx_atime: StatxTimestamp {
                tv_sec: inner.atime().tv_sec as _,
                tv_nsec: inner.atime().tv_nsec as _,
            },
            stx_btime: StatxTimestamp {
                tv_sec: 0,
                tv_nsec: 0,
            },
            stx_ctime: StatxTimestamp {
                tv_sec: inner.ctime().tv_sec as _,
                tv_nsec: inner.ctime().tv_nsec as _,
            },
            stx_mtime: StatxTimestamp {
                tv_sec: inner.mtime().tv_sec as _,
                tv_nsec: inner.mtime().tv_nsec as _,
            },
            stx_rdev_major: 0,
            stx_rdev_minor: 0,
            stx_dev_major: 0,
            stx_dev_minor: 0,
            stx_mnt_id: 0,
            stx_dio_mem_align: 0,
            std_dio_offset_align: 0,
            stx_subvol: 0,
            stx_atomic_write_unit_min: 0,
            stx_atomic_write_unit_max: 0,
            stx_atomic_write_segments_max: 0,
            stx_dio_read_offset_align: 0,
        }
    }

    fn symlink(&self, target_path: &str, link_path: &str) -> Result<Arc<dyn Inode>, SysError> {
        namespace_change();
        let file = self.file.lock();
        // create symlink
        file.symlink_create(target_path, link_path).map_err(|e| SysError::from_i32(e))?;
        // get the symlink Inode
        Ok(Arc::new(Ext4Inode::new(
            self.inode_inner().super_block.clone().unwrap(),
            link_path,
            InodeTypes::EXT4_DE_SYMLINK
        )))
    }

    fn link(&self, target_path: &str) -> Result<usize, SysError> {
        namespace_change();
        self.backend_empty.store(false, Ordering::Relaxed);
        let file = self.file.lock();
        // create hard link
        file.link_create(target_path).map_err(|e| SysError::from_i32(e))?;
        Ok(0)
    }

    fn readlink(&self) -> Result<String, SysError> {
        let file = self.file.lock();
        // lwext4 reports raw bytes, with no trailing NUL. A full buffer
        // must not be passed to CString::from_vec_with_nul().unwrap().
        let mut bytes = vec![0u8; 4096];
        let len = file.symlink_read(&mut bytes).map_err(SysError::from_i32)?;
        if len >= bytes.len() { return Err(SysError::ENAMETOOLONG); }
        bytes.truncate(len);
        String::from_utf8(bytes).map_err(|_| SysError::EINVAL)
    }

    /// remove the file that Ext4Inode holds
    fn unlink(&self) -> Result<usize, i32> {
        namespace_change();
        let mut file = self.file.lock();
        let itype = file.get_type();
        let cpath = file.get_path();
        let path = cpath.to_str().unwrap();
        let result = match itype {
            InodeTypes::EXT4_DE_REG_FILE => {
                file.file_remove(path)
            }
            InodeTypes::EXT4_DE_DIR => {
                file.dir_rm(path)
            }
            _ => {
                panic!("not support");
            }
        };
        if result.is_ok() {
            self.on_unlinked();
        }
        result
    }

    fn remove(&self, name: &str, mode: InodeMode) -> Result<usize, i32> {
        namespace_change();
        let ty = InodeTypes::from(mode);
        let mut file = self.file.lock();
        let parent_path = String::from(file.get_path().to_str().unwrap());
        let fpath = Self::backend_path(&parent_path, name).map_err(|e| e as i32)?;

        log::debug!("[Ext4Inode] remove {}", fpath);
        //let fpath = self.path_deal_with(&fpath);
        let fpath = fpath.as_str();

        assert!(!fpath.is_empty()); // already check at `root.rs`

        match ty {
            InodeTypes::EXT4_DE_REG_FILE | InodeTypes::EXT4_DE_SYMLINK => {
                file.file_remove(fpath)
            }
            InodeTypes::EXT4_DE_DIR => {
                file.dir_rm(fpath)
            }
            _ => {
                panic!("not support");
            }
        }
    }

    fn rename(&self, target: &str, new_inode: Option<Arc<dyn Inode>>) -> Result<(), SysError> {
        namespace_change();
        self.backend_empty.store(false, Ordering::Relaxed);
        let mut file = self.file.lock();
        let path = file.get_path();
        let old_path = path.to_str().expect("failed");
        let ty = file.get_type();
        let old_mode = InodeMode::from_inode_type(ty).get_type();
        log::debug!("old mode: {:x}", old_mode.bits());
        log::debug!("[Ext4] rename {} -> {}", old_path, target);
        if let Some(new) = new_inode {
            let new_mode = new.inode_type();
            if new_mode != old_mode {
                return match (old_mode, new_mode) {
                    (InodeMode::FILE, InodeMode::DIR) => Err(SysError::EISDIR),
                    (InodeMode::DIR, InodeMode::FILE) => Err(SysError::ENOTDIR),
                    _ => unimplemented!(),
                };
            }
            let _ = match new_mode {
                InodeMode::FILE => file.file_remove(target),
                InodeMode::DIR => file.dir_rm(target),
                _ => unimplemented!(),
            };
        }
        let _ = match old_mode {
            InodeMode::FILE => file.file_rename(old_path, target),
            InodeMode::DIR => file.dir_mv(old_path, target),
            _ => unimplemented!(),
        };
        Ok(())
    }

    fn on_unlinked(&self) {
        // The pathname can be reused immediately. Keep dirty pages alive
        // for old file descriptors, but never write them to a namesake.
        self.unlinked.store(true, Ordering::Release);
    }
}

impl Drop for Ext4Inode {
    fn drop(&mut self) {
        log::debug!("Drop struct Inode");
        if self.unlinked.load(Ordering::Relaxed) {
            return;
        }
        if let Err(error) = self.write_dirty_pages() {
            log::debug!("ext4 inode writeback on release failed: {:?}", error);
        }
    }
}

/// translate between InodeTypes and InodeMode
impl InodeMode {
    pub fn from_inode_type(itype: InodeTypes) -> Self {
        let perm_mode = InodeMode::OWNER_MASK | InodeMode::GROUP_MASK | InodeMode::OTHER_MASK;
        let file_mode = match itype {
            InodeTypes::EXT4_DE_DIR => InodeMode::DIR,
            InodeTypes::EXT4_DE_REG_FILE => InodeMode::FILE,
            InodeTypes::EXT4_DE_CHRDEV => InodeMode::CHAR,
            InodeTypes::EXT4_DE_FIFO => InodeMode::FIFO,
            InodeTypes::EXT4_DE_BLKDEV => InodeMode::BLOCK,
            InodeTypes::EXT4_DE_SOCK => InodeMode::SOCKET,
            InodeTypes::EXT4_DE_SYMLINK => InodeMode::LINK,
            _ => InodeMode::TYPE_MASK,
        };
        file_mode | perm_mode
    }

    pub fn get_type(self) -> Self {
        self.intersection(InodeMode::TYPE_MASK)
    }
}

impl From<InodeMode> for InodeTypes {
    fn from(mode: InodeMode) -> Self {
        match mode.intersection(InodeMode::TYPE_MASK) {
            InodeMode::DIR => InodeTypes::EXT4_DE_DIR,
            InodeMode::FILE => InodeTypes::EXT4_DE_REG_FILE,
            InodeMode::LINK => InodeTypes::EXT4_DE_SYMLINK,
            InodeMode::CHAR => InodeTypes::EXT4_DE_CHRDEV,
            InodeMode::BLOCK => InodeTypes::EXT4_DE_BLKDEV,
            InodeMode::FIFO => InodeTypes::EXT4_DE_FIFO,
            InodeMode::SOCKET => InodeTypes::EXT4_DE_SOCK,
            _ => InodeTypes::EXT4_DE_UNKNOWN,
        }
    }
}

