//! Bounded, ordered transport for pipes and loopback streams. TCP and
//! pipes share one retention cap. No sender memory is exposed without COW.
use super::RingBuffer;
#[cfg(not(feature = "smp"))]
use crate::mm::UserSliceRaw;
use crate::config::PAGE_SIZE;
#[cfg(not(feature = "smp"))]
use {
    crate::mm::{FrameTracker, UserVmSpace},
    alloc::collections::VecDeque,
    core::sync::atomic::{AtomicUsize, Ordering},
    hal::{addr::RangePPNHal, util::smart_point::StrongArc},
};

// Pages always precede bytes. While the ordinary ring has any data,
// writes go to its tail. A short read can consume part of a page.
pub(crate) struct PageStream {
    limit: usize,
    bytes: RingBuffer,
    #[cfg(not(feature = "smp"))]
    pages: VecDeque<StrongArc<FrameTracker>>,
    offset: usize,
}

#[cfg(not(feature = "smp"))]
static QUEUED_PAGES: AtomicUsize = AtomicUsize::new(0);

// A pipe reader can repeatedly supply an unaligned destination. Retain
// both sides of one completed transfer. Physical identity is meaningful
// only while these references pin the actual protected frames.
#[cfg(not(feature = "smp"))]
#[derive(Default)]
pub(crate) struct ShiftedRead {
    offset: usize,
    src: VecDeque<StrongArc<FrameTracker>>,
    dst: VecDeque<StrongArc<FrameTracker>>,
}

#[cfg(not(feature = "smp"))]
impl ShiftedRead {
    pub(crate) fn clear(&mut self) {
        let retained = self.src.len() + self.dst.len();
        if retained != 0 {
            self.src.clear();
            self.dst.clear();
            QUEUED_PAGES.fetch_sub(retained, Ordering::Relaxed);
        }
    }

    // Only a private writable anonymous mapping can reuse a snapshot.
    // Recheck every covered PTE, including after fork, remap or mprotect.
    pub(crate) fn matches_dst(&self, vm: &UserVmSpace, addr: usize, len: usize) -> bool {
        use hal::{addr::{VirtAddr, VirtAddrHal}, pagetable::{MapPerm, PageTableEntryHal}};
        if self.src.is_empty() || addr % PAGE_SIZE != self.offset || len != self.src.len() * PAGE_SIZE {
            return false;
        }
        let Some(area) = vm.get_area_ref(VirtAddr(addr)) else { return false };
        if !area.file.is_none() || !area.map_flags.is_empty() || addr + len > area.range_va.end.0
            || area.map_perm != (MapPerm::U | MapPerm::R | MapPerm::W) {
            return false;
        }
        let mut vpn = VirtAddr(addr).floor() + 1;
        let mut remaining = self.dst.as_slices().0;
        // dst is only ever cleared and filled from the back.
        if remaining.len() != self.dst.len() { return false; }
        while !remaining.is_empty() {
            let Some(ptes) = vm.get_page_table().small_entries_from(vpn) else { return false };
            let n = remaining.len().min(ptes.len());
            for (frame, pte) in remaining.iter().zip(ptes) {
                if !pte.is_valid() || !pte.is_user() || !pte.is_readable() || pte.is_writable()
                    || !pte.is_cow() || pte.ppn() != frame.range_ppn.start { return false; }
            }
            remaining = &remaining[n..];
            vpn += n;
        }
        true
    }
}

#[cfg(not(feature = "smp"))]
impl Drop for ShiftedRead {
    fn drop(&mut self) { self.clear(); }
}

impl PageStream {
    #[inline]
    pub(crate) fn new(limit: usize, initial: usize) -> Self {
        Self {
            limit,
            bytes: RingBuffer::stream(limit, initial),
            #[cfg(not(feature = "smp"))]
            pages: VecDeque::new(),
            offset: 0,
        }
    }

    #[inline]
    fn pending_bytes(&self) -> usize {
        #[cfg(not(feature = "smp"))]
        {
            self.pages.len() * PAGE_SIZE - self.offset
        }
        #[cfg(feature = "smp")]
        {
            0
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.pending_bytes() + self.bytes.len()
    }
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub(crate) fn is_full(&self) -> bool {
        self.len() == self.limit || self.bytes.is_full()
    }

    #[inline]
    pub(crate) fn write_atomic(&mut self, data: &[u8]) -> usize {
        if self.pending_bytes() != 0 && data.len() > self.limit - self.len() {
            return 0;
        }
        self.bytes.write_atomic(data)
    }

    #[inline]
    pub(crate) fn write(&mut self, data: &[u8]) -> usize {
        if self.pending_bytes() == 0 {
            return self.bytes.write(data);
        }
        let available = self.limit - self.len();
        self.bytes.write(&data[..data.len().min(available)])
    }

    #[inline]
    pub(crate) fn read(&mut self, data: &mut [u8]) -> usize {
        #[cfg(not(feature = "smp"))]
        if !self.pages.is_empty() {
            return self.read_pages(data);
        }
        self.bytes.read(data)
    }

    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn read_pages(&mut self, data: &mut [u8]) -> usize {
        let before = self.pages.len();
        let mut n = 0;
        while let Some(frame) = self.pages.front() {
            let part = (data.len() - n).min(PAGE_SIZE - self.offset);
            let src = frame.range_ppn.get_slice::<u8>();
            crate::utils::fast_copy(
                &mut data[n..n + part],
                &src[self.offset..self.offset + part],
            );
            n += part;
            self.offset += part;
            if self.offset == PAGE_SIZE {
                self.offset = 0;
                self.pages.pop_front();
            }
            if n == data.len() {
                break;
            }
        }
        let consumed = before - self.pages.len();
        if consumed != 0 {
            QUEUED_PAGES.fetch_sub(consumed, Ordering::Relaxed);
        }
        n
    }

    // Whole input pages, partial output edges. On a hit the middle
    // already contains exactly these bytes and is still write protected.
    // No virtual slice spans a page-table mutation.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn read_shifted(&mut self, vm: &mut UserVmSpace, addr: usize,
        len: usize, last: &mut ShiftedRead) -> Option<usize> {
        use hal::addr::VirtAddr;
        let shift = addr % PAGE_SIZE;
        let count = len / PAGE_SIZE;
        if shift == 0 || len % PAGE_SIZE != 0 || !(4..=32).contains(&count)
            || self.offset != 0 || self.pages.len() < count {
            return None;
        }
        let area = vm.get_area_ref(VirtAddr(addr))?;
        if !area.file.is_none() || !area.map_flags.is_empty() || addr + len > area.range_va.end.0 {
            return None;
        }
        let head = PAGE_SIZE - shift;
        if last.matches_dst(vm, addr, len)
            && self.pages.iter().zip(&last.src).all(|(a,b)| a.range_ppn.start == b.range_ppn.start)
        {
            let first = UserSliceRaw::new(addr as *mut u8, head).ensure_write(vm)?;
            let tail = UserSliceRaw::new((addr + len - shift) as *mut u8, shift).ensure_write(vm)?;
            super::fast_copy(first.to_mut(), &self.pages[0].range_ppn.get_slice::<u8>()[..head]);
            super::fast_copy(tail.to_mut(), &self.pages[count-1].range_ppn.get_slice::<u8>()[head..]);
            self.pages.drain(..count);
            QUEUED_PAGES.fetch_sub(count, Ordering::Relaxed);
            return Some(len);
        }
        last.clear();
        if QUEUED_PAGES.load(Ordering::Relaxed) + 2 * count > 8192
            || crate::mm::allocator::frame_counts().1 < 16384 { return None; }
        last.src.try_reserve(count).ok()?;
        last.dst.try_reserve(count - 1).ok()?;
        // Copy once as in read_pages. No second copy to populate the cache.
        {
            let output = UserSliceRaw::new(addr as *mut u8, len).ensure_write(vm)?;
            for (dst, frame) in output.to_mut().chunks_exact_mut(PAGE_SIZE).zip(&self.pages) {
                super::fast_copy(dst, frame.range_ppn.get_slice::<u8>());
            }
        }
        if vm.stream_pages(addr + head, count - 1, true, &mut last.dst).is_some() {
            last.offset = shift;
            last.src.extend(self.pages.drain(..count));
            QUEUED_PAGES.fetch_add(count - 1, Ordering::Relaxed);
        } else {
            self.pages.drain(..count);
            QUEUED_PAGES.fetch_sub(count, Ordering::Relaxed);
        }
        Some(len)
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn transfer(
        &mut self,
        vm: &mut UserVmSpace,
        addr: usize,
        len: usize,
        send: bool,
    ) -> Option<usize> {
        let available = if send {
            if !self.bytes.is_empty() {
                return None;
            }
            self.limit - self.len()
        } else {
            if self.offset != 0 {
                return None;
            }
            self.pending_bytes()
        };
        let count = len.min(available).min(128 * 1024) / PAGE_SIZE;
        if count < 4 {
            return None;
        }
        if send {
            // At most 32 MiB retained globally. Reserve before touching PTEs.
            if QUEUED_PAGES.load(Ordering::Relaxed) + count > 8192
                || crate::mm::allocator::frame_counts().1 < 16384
            {
                return None;
            }
            self.pages.try_reserve(count).ok()?;
        }
        vm.stream_pages(addr, count, send, &mut self.pages)?;
        if send {
            QUEUED_PAGES.fetch_add(count, Ordering::Relaxed);
        } else {
            self.pages.drain(..count);
            QUEUED_PAGES.fetch_sub(count, Ordering::Relaxed);
        }
        Some(count * PAGE_SIZE)
    }
}

#[cfg(not(feature = "smp"))]
impl Drop for PageStream {
    fn drop(&mut self) {
        if !self.pages.is_empty() {
            QUEUED_PAGES.fetch_sub(self.pages.len(), Ordering::Relaxed);
        }
    }
}
