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

    // Only the existing byte ring may be touched with interrupts
    // masked. No growth, pending frames, page-table edits or release.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) unsafe fn resident_bytes(&mut self, ptr: usize, len: usize, send: bool) -> Option<usize> {
        if !self.pages.is_empty() { return None; }
        if send {
            if len > self.bytes.room_without_growth() { return None; }
            Some(self.bytes.write(unsafe { core::slice::from_raw_parts(ptr as *const u8, len) }))
        } else {
            if self.bytes.is_empty() { return None; }
            Some(self.bytes.read(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) }))
        }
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
                super::copy_resident(dst, frame.range_ppn.get_slice::<u8>());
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

// An immutable block shared by adjacent loopback writes. Capturing it
// uses the normal single-owner COW protocol. The cached PTE words are
// useful only while all physical frames remain pinned by this object.
// Neither a virtual address nor a hash alone authorizes a reuse.
#[cfg(not(feature = "smp"))]
pub(crate) struct PageRun {
    frames: VecDeque<StrongArc<FrameTracker>>,
    entries: alloc::vec::Vec<usize>,
}

#[cfg(not(feature = "smp"))]
impl PageRun {
    pub(crate) fn capture(vm: &mut UserVmSpace, addr: usize, len: usize) -> Option<Self> {
        if len < 4 * PAGE_SIZE { return None; }
        Self::capture_private(vm, addr, len)
    }

    fn capture_private(vm: &mut UserVmSpace, addr: usize, len: usize) -> Option<Self> {
        use hal::{addr::{VirtAddr, VirtAddrHal}, pagetable::PageTableEntryHal};
        let count = len / PAGE_SIZE;
        if !(1..=32).contains(&count) || (addr | len) % PAGE_SIZE != 0
            || QUEUED_PAGES.load(Ordering::Relaxed) + count > 8192
            || crate::mm::allocator::frame_counts().1 < 16384 {
            return None;
        }
        let mut frames = VecDeque::new();
        let mut entries = alloc::vec::Vec::new();
        frames.try_reserve_exact(count).ok()?;
        entries.try_reserve_exact(count).ok()?;
        vm.stream_pages(addr, count, true, &mut frames)?;
        let mut vpn = VirtAddr(addr).floor();
        while entries.len() < count {
            let leaves = vm.get_page_table().small_entries_from(vpn)?;
            for pte in leaves.iter().take(count - entries.len()) {
                if !pte.is_valid() || !pte.is_readable() || !pte.is_user()
                    || !pte.is_cow() || pte.is_writable()
                    || pte.ppn() != frames[entries.len()].range_ppn.start { return None; }
                entries.push(pte.bits);
                vpn += 1;
            }
        }
        QUEUED_PAGES.fetch_add(count, Ordering::Relaxed);
        Some(Self { frames, entries })
    }

    #[inline]
    pub(crate) fn len(&self) -> usize { self.entries.len() * PAGE_SIZE }

    // Recheck the VMA and every leaf under the VM lock, on both send
    // and receive. Even a single changed bit takes the general path.
    pub(crate) fn matches(&self, vm: &UserVmSpace, addr: usize, len: usize) -> bool {
        self.len() == len && self.matches_prefix(vm, addr, len)
    }

    fn matches_prefix(&self, vm: &UserVmSpace, addr: usize, len: usize) -> bool {
        use crate::mm::vm::{UserVmAreaType, UserVmFile};
        use hal::{addr::{VirtAddr, VirtAddrHal}, pagetable::MapPerm};
        if len == 0 || len > self.len() || (addr | len) % PAGE_SIZE != 0 { return false; }
        let Some(area) = vm.get_area_ref(VirtAddr(addr)) else { return false; };
        let Some(end) = addr.checked_add(len) else { return false; };
        if !matches!(area.vma_type, UserVmAreaType::Mmap | UserVmAreaType::Heap)
            || (area.vma_type == UserVmAreaType::Heap && !vm.inside_brk(addr, end))
            || !area.map_flags.is_empty()
            || matches!(area.file, UserVmFile::Shm(_)) || end > area.range_va.end.0
            || area.map_perm != (MapPerm::U | MapPerm::R | MapPerm::W) { return false; }
        let mut vpn = VirtAddr(addr).floor();
        let want = &self.entries[..len / PAGE_SIZE];
        let Some(leaf) = vm.get_page_table().small_entries_from(vpn) else { return false; };
        // A run has at most 32 pages. Compare the common single-table
        // span directly, or split exactly once at a leaf-table boundary.
        if let Some(first) = leaf.get(..want.len()) {
            return Self::same_entries(first, want);
        }
        let (head, tail) = want.split_at(leaf.len());
        if !Self::same_entries(leaf, head) { return false; }
        vpn += head.len();
        let Some(next) = vm.get_page_table().small_entries_from(vpn) else { return false; };
        next.get(..tail.len()).is_some_and(|rest| Self::same_entries(rest, tail))
    }

    // Compare every PTE bit including the frame number, access rights
    // and COW. Slices have equal lengths and never cross a leaf table.
    #[inline]
    fn same_entries(entries: &[hal::pagetable::PageTableEntry], saved: &[usize]) -> bool {
        if entries.len() != saved.len() { return false; }
        let mut tail = entries;
        let mut end = saved;
        while let (Some((p, a)), Some((e, b))) =
            (tail.split_first_chunk::<4>(), end.split_first_chunk::<4>())
        {
            tail = a;
            end = b;
            if p[0].bits != e[0] || p[1].bits != e[1]
                || p[2].bits != e[2] || p[3].bits != e[3] { return false; }
        }
        tail.iter().zip(end).all(|(p, &e)| p.bits == e)
    }

    pub(crate) fn receive(&self, vm: &mut UserVmSpace, addr: usize) -> Option<()> {
        self.receive_prefix(vm, addr, self.len())
    }

    // Map only the complete payload pages. A caller with a partial
    // datagram tail must copy its valid bytes separately.
    pub(crate) fn receive_prefix(&self, vm: &mut UserVmSpace, addr: usize, len: usize) -> Option<()> {
        if len == 0 || len > self.len() || (addr | len) % PAGE_SIZE != 0 { return None; }
        if self.matches_prefix(vm, addr, len) { return Some(()); }
        let count = len / PAGE_SIZE;
        let mut incoming = VecDeque::new();
        incoming.try_reserve_exact(count).ok()?;
        incoming.extend(self.frames.iter().take(count).cloned());
        vm.stream_pages(addr, count, false, &mut incoming)
    }

    pub(crate) fn copy_to(&self, mut offset: usize, dst: &mut [u8]) {
        let mut out = dst;
        while !out.is_empty() {
            let frame = &self.frames[offset / PAGE_SIZE];
            let source = &frame.range_ppn.get_slice::<u8>()[offset % PAGE_SIZE..];
            let n = out.len().min(source.len());
            super::copy_resident(&mut out[..n], &source[..n]);
            out = &mut out[n..];
            offset += n;
        }
    }
}

#[cfg(not(feature = "smp"))]
impl Drop for PageRun {
    fn drop(&mut self) { QUEUED_PAGES.fetch_sub(self.frames.len(), Ordering::Relaxed); }
}

// The last receive can be followed by another send of the same
// protected pages after the stream has drained. Keep at most 2 MiB of
// the existing page budget for that case, one entry per direction.
// Reuse is opportunistic, never necessary for a transfer to complete.
#[cfg(not(feature = "smp"))]
static IDLE_PAGES: AtomicUsize = AtomicUsize::new(0);

#[cfg(not(feature = "smp"))]
#[derive(Default)]
pub(crate) struct LastRun {
    run: Option<alloc::sync::Arc<PageRun>>,
    timestamp: usize,
}

#[cfg(not(feature = "smp"))]
impl LastRun {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool { self.run.is_none() }

    #[inline]
    pub(crate) fn clear(&mut self) {
        if let Some(run) = self.run.take() {
            IDLE_PAGES.fetch_sub(run.frames.len(), Ordering::Relaxed);
        }
    }

    pub(crate) fn retain(&mut self, run: alloc::sync::Arc<PageRun>) {
        self.clear();
        if IDLE_PAGES.load(Ordering::Relaxed) + run.frames.len() <= 512
            && crate::mm::allocator::frame_counts().1 > 16384 {
            IDLE_PAGES.fetch_add(run.frames.len(), Ordering::Relaxed);
            self.timestamp = crate::timer::get_coarse_time_ticks();
            self.run = Some(run);
        }
    }

    // On the next access, invalidate stale entries even if the socket
    // survived for a long time. Shutdown and destruction clear eagerly.
    pub(crate) fn take(&mut self) -> Option<alloc::sync::Arc<PageRun>> {
        use hal::timer::{Timer, TimerHal};
        let run = self.run.take()?;
        IDLE_PAGES.fetch_sub(run.frames.len(), Ordering::Relaxed);
        if crate::timer::get_coarse_time_ticks().wrapping_sub(self.timestamp)
            > Timer::get_timer_freq() / 50 || crate::mm::allocator::frame_counts().1 <= 16384 {
            return None;
        }
        Some(run)
    }
}

#[cfg(not(feature = "smp"))]
impl Drop for LastRun {
    fn drop(&mut self) { self.clear(); }
}

// An already delivered partial page is reusable only while *both*
// snapshots survive. A weak identity cannot alias a recycled PageRun:
// the allocation stays reserved until the weak reference is gone.
// The pinned page belongs to the recipient and retains its own suffix.
// This type never hands its page to a different address space.
#[cfg(not(feature = "smp"))]
#[derive(Default)]
pub(crate) struct DeliveredTail {
    source: alloc::sync::Weak<PageRun>,
    dest: LastRun,
    len: usize,
}

#[cfg(not(feature = "smp"))]
impl DeliveredTail {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool { self.len == 0 }

    pub(crate) fn clear(&mut self) {
        if self.len == 0 { return; }
        self.dest.clear();
        self.source = alloc::sync::Weak::new();
        self.len = 0;
    }

    pub(crate) fn matches(&self, source: &alloc::sync::Arc<PageRun>, vm: &UserVmSpace,
        addr: usize, len: usize) -> bool {
        use hal::timer::{Timer, TimerHal};
        len != 0 && len <= self.len
            && self.source.as_ptr() == alloc::sync::Arc::as_ptr(source)
            && self.dest.run.as_ref().is_some_and(|run| run.matches(vm, addr, PAGE_SIZE))
            && crate::timer::get_coarse_time_ticks().wrapping_sub(self.dest.timestamp)
                <= Timer::get_timer_freq() / 50
    }

    // Only called *after* copying the specified bytes to a preflighted
    // destination. On failure there is nothing to unwind or retry.
    pub(crate) fn remember(&mut self, source: &alloc::sync::Arc<PageRun>, vm: &mut UserVmSpace,
        addr: usize, len: usize) {
        self.clear();
        if len < PAGE_SIZE / 2 || IDLE_PAGES.load(Ordering::Relaxed) >= 512 { return; }
        use crate::mm::vm::UserVmAreaType;
        let Some(area) = vm.get_area_ref(hal::addr::VirtAddr(addr)) else { return; };
        if !matches!(area.vma_type, UserVmAreaType::Mmap | UserVmAreaType::Heap)
            || area.file.is_shm() || !area.map_flags.is_empty() { return; }
        // A MAP_PRIVATE file destination is eligible only after copyout
        // has broken COW. Require a writable dirty leaf. capture_private
        // also checks exclusive frame ownership before write protection.
        if area.file.is_file() && vm.resident_buffer(addr, PAGE_SIZE, true).is_none() {
            return;
        }
        let Some(page) = PageRun::capture_private(vm, addr, PAGE_SIZE) else { return; };
        if let Ok(page) = alloc::sync::Arc::try_new(page) {
            self.dest.retain(page);
            self.source = alloc::sync::Arc::downgrade(source);
            self.len = len;
        }
    }
}
