//! Implementation of [`FrameAllocator`] which
//! controls all the frames in the operating system.
use crate::sync::mutex::spin_mutex::SpinMutex;
use crate::sync::mutex::{Spin, SpinLock};
use crate::sync::UPSafeCell;
use alloc::alloc::Allocator;
use alloc::vec::Vec;
use bitmap_allocator::{BitAlloc, BitAlloc16M, BitAlloc4K};
use buddy_system_allocator::Heap;
use hal::addr::{PhysAddr, PhysAddrHal, PhysPageNum, PhysPageNumHal, RangePPNHal};
use hal::allocator::FrameAllocatorHal;
use hal::constant::{Constant, ConstantsHal};
use hal::println;
use log::info;
use core::alloc::Layout;
use core::fmt::{self, Debug, Formatter};
use core::ops::Range;
use core::ptr::NonNull;
use lazy_static::*;

trait FrameAllocatorTrait {
    const DEFAULT: Self;
    fn init(&mut self, range_pa: Range<PhysAddr>);
    fn alloc_contiguous(&mut self, size: usize, align_log2: usize) -> Option<Range<PhysPageNum>>;
    fn dealloc_contiguous(&mut self, range_ppn: Range<PhysPageNum>);
}

// Keep the page numbers of recently returned single frames. No frames
// are pinned: a failed contiguous request drains the cache to the bitmap.
const FRAME_CACHE_CAP: usize = 32768;
// Keep returned short extents intact. Entries are free, not a reservation.
// A burst of short-file unlinks can otherwise overflow into the single
// stack, where unrelated frees break up the range on the next allocation.
// Index by offset from range.start, so four times as many runs need
// only 96 KiB more metadata. Every entry remains splittable/drainable.
const RUN_CAP: usize = 16384;
const _: () = assert!(BitAlloc16M::CAP <= u32::MAX as usize);

/// Bitmap Frame Allocator, the supported maximum memory space is 64GiB
#[repr(C)]
struct BitMapFrameAllocator {
    range: Range<PhysPageNum>,
    last: usize,
    // [next, range.end) is free and never appears in the bitmap or cache.
    // The bitmap holds returned frames and alignment gaps below next.
    next: usize,
    cache_len: usize,
    run_len: [usize; 3],
    total: usize,
    align_log2: usize,
    /// O(1) hot LIFO cache for single-page allocations/frees
    free_cache: [usize; FRAME_CACHE_CAP],
    runs: [[u32; RUN_CAP]; 3],
    run_cursor: usize,
    inner: bitmap_allocator::BitAlloc16M,
}

impl FrameAllocatorTrait for BitMapFrameAllocator {
    const DEFAULT: Self = BitMapFrameAllocator {
        range: PhysPageNum(0)..PhysPageNum(0),
        align_log2: 8,
        inner: bitmap_allocator::BitAlloc16M::DEFAULT,
        total: 0,
        last: 0,
        free_cache: [0; FRAME_CACHE_CAP],
        cache_len: 0,
        runs: [[0; RUN_CAP]; 3],
        run_cursor: 0,
        run_len: [0; 3],
        next: 0,
    };

    fn init(&mut self, range_pa: Range<PhysAddr>) {
        // aligned start --- real start --- real end
        // aligned start..real start is unused
        assert!(range_pa.start.0 < range_pa.end.0, "no RAM above kernel image");
        let start = range_pa.start.ceil();
        let aligned_start = start.0 & !((1 << self.align_log2) - 1);
        let aligned_range_ppn = PhysPageNum::from(aligned_start)..range_pa.end.floor();
        self.range = aligned_range_ppn.clone();
        let beg = start.0 - aligned_range_ppn.start.0;
        let end = aligned_range_ppn.end.0 - aligned_range_ppn.start.0;
        self.total = end - beg;
        self.last = self.total;
        info!("[FrameAllocator] pages: {}", self.last);
        self.next = start.0;
    }
    
    fn alloc_contiguous(&mut self, size: usize, align_log2: usize) -> Option<Range<PhysPageNum>> {
        if size == 1 && align_log2 == 0 {
            let n = self.take_one()?;
            return Some(PhysPageNum(n)..PhysPageNum(n + 1));
        }
        if size == 0 || size > self.last || align_log2 >= usize::BITS as usize {
            return None;
        }
        let base = self.range.start.0;
        if self.next < self.range.end.0 {
            let mask = (1usize << align_log2) - 1;
            let start = self.next.checked_add(mask)? & !mask;
            if start + size <= self.range.end.0 {
                if self.next < start {
                    self.inner.insert(self.next - base..start - base);
                }
                self.next = start + size;
                self.last -= size;
                return Some(PhysPageNum(start)..PhysPageNum(self.next));
            }
            // A large allocation may span the frontier. Expose the tail
            // exactly once before looking for contiguous returned pages.
            self.inner.insert(self.next - base..self.range.end.0 - base);
            self.next = self.range.end.0;
        }
        // The slow path aligns relative to base. A larger alignment needs
        // an absolute page boundary even when base is not suitably aligned.
        let (base_alignment, end) = (self.align_log2, self.range.end.0);
        let search = |bitmap: &mut BitAlloc16M| {
            if align_log2 <= base_alignment {
                bitmap.alloc_contiguous(None, size, align_log2)
            } else {
                let step = 1usize << align_log2;
                let start = base.checked_add(step - 1)? & !(step - 1);
                (start..=end - size).step_by(step)
                    .find_map(|n| bitmap.alloc_contiguous(Some(n - base), size, 0))
            }
        };
        let mut allocation = search(&mut self.inner);
        if allocation.is_none() && (self.cache_len > 0 || self.run_len != [0; 3]) {
            self.drain_runs();
            while self.cache_len > 0 {
                self.cache_len -= 1;
                let ppn = self.free_cache[self.cache_len];
                assert!(self.inner.dealloc(ppn - base));
            }
            allocation = search(&mut self.inner);
        }
        let mut start = match allocation {
            Some(v) => v,
            None => {
                return None
            },
        };
        self.last -= size;
        start += self.range.start.0;
        let range_ppn = PhysPageNum(start)..PhysPageNum(start + size);
        Some(range_ppn)
    }
    
    #[inline(always)]
    fn dealloc_contiguous(&mut self, range_ppn: Range<PhysPageNum>) {
        let size = range_ppn.end.0 - range_ppn.start.0;
        // Capture each stack cursor before writing a slot. These arrays
        // are much larger than the hot counters and only the stack top
        // is needed for an immediate reuse.
        if size == 1 {
            let top = self.cache_len;
            if top < FRAME_CACHE_CAP {
                self.free_cache[top] = range_ppn.start.0;
                self.cache_len = top + 1;
                self.last += 1;
                return;
            }
        } else if (2..=4).contains(&size) {
            let i = size - 2;
            let top = self.run_len[i];
            if top < RUN_CAP {
                self.runs[i][top] = (range_ppn.start.0 - self.range.start.0) as u32;
                self.run_len[i] = top + 1;
                self.last += size;
                return;
            }
        }
        self.return_overflow(range_ppn.start, size);
    }
}

impl BitMapFrameAllocator {
    // Keep range splitting and the bitmap off the final-unlink stack.
    #[inline(never)]
    fn return_overflow(&mut self, page: PhysPageNum, size: usize) {
        if size == 0 { return; }
        if (2..=4).contains(&size) && self.cache_len + size <= FRAME_CACHE_CAP {
            for n in (page.0..page.0 + size).rev() {
                self.free_cache[self.cache_len] = n;
                self.cache_len += 1;
            }
            self.last += size;
            return;
        }
        self.return_to_bitmap(page, size);
    }

    #[inline(never)]
    fn return_to_bitmap(&mut self, page: PhysPageNum, size: usize) {
        let start = page.0 - self.range.start.0;
        if size == 1 {
            assert!(self.inner.dealloc(start));
        } else {
            assert!(self.inner.dealloc_contiguous(start, size));
        }
        self.last += size;
    }

    #[inline(always)]
    fn take_one(&mut self) -> Option<usize> {
        let n = if self.cache_len != 0 {
            self.cache_len -= 1;
            self.free_cache[self.cache_len]
        } else if self.next < self.range.end.0 {
            let n = self.next;
            self.next += 1;
            n
        } else {
            self.take_fragment()?
        };
        self.last -= 1;
        Some(n)
    }

    #[inline(never)]
    fn take_fragment(&mut self) -> Option<usize> {
        if self.run_len != [0; 3] { return self.split_run(); }
        Some(self.inner.alloc()? + self.range.start.0)
    }
}

/// frame allocator (never called from IRQ handlers)
static FRAME_ALLOCATOR: SpinLock<BitMapFrameAllocator> = SpinLock::new(BitMapFrameAllocator::DEFAULT);


#[allow(missing_docs)]
#[derive(Debug, Clone)]
pub struct FrameAllocator;

pub type FrameTracker = hal::common::FrameTracker<FrameAllocator>;

impl FrameAllocatorHal for FrameAllocator {
    #[inline]
    fn zero_frame(&self, bytes: &mut [u8]) {
        crate::utils::fast_zero(bytes);
    }

    fn alloc_with_align(&self, cnt: usize, align_log2: usize) -> Option<Range<PhysPageNum>> {
        if cnt == 0 {
            return None
        }
        // Keep single-page demand faults and page table growth off the
        // large contiguous-search stack frame. Failure still reaches the
        // same cache reclaim path after releasing the allocator lock.
        if cnt == 1 && align_log2 == 0 {
            if let Some(n) = FRAME_ALLOCATOR.lock().take_one() {
                return Some(PhysPageNum(n)..PhysPageNum(n + 1));
            }
        } else if let Some(range) = FRAME_ALLOCATOR.lock().alloc_contiguous(cnt, align_log2) {
            return Some(range);
        }
        if crate::fs::page::cache::reclaim_all_disk_cache() > 0 {
            if let Some(range) = FRAME_ALLOCATOR.lock().alloc_contiguous(cnt, align_log2) {
                return Some(range);
            }
        }
        log::debug!("cannot alloc size: {cnt}, align_log2: {align_log2}");
        None
    }

    #[inline(always)]
    fn dealloc(&self, range_ppn: Range<PhysPageNum>) {
        let mut alloc_guard = FRAME_ALLOCATOR.lock();
        alloc_guard.dealloc_contiguous(range_ppn)
    }
}

unsafe impl Allocator for FrameAllocator {
    fn allocate(&self, layout: core::alloc::Layout) -> Result<core::ptr::NonNull<[u8]>, alloc::alloc::AllocError> {
        let pg_cnt = (layout.size() - 1 + Constant::PAGE_SIZE) / Constant::PAGE_SIZE;
        let pg_align = (layout.align() - 1 + Constant::PAGE_SIZE) / Constant::PAGE_SIZE;
        let frame = FrameAllocatorHal::alloc_with_align(self, pg_cnt, super::log2(pg_align))
            .ok_or(alloc::alloc::AllocError)?;
        NonNull::new(&mut frame.get_slice_mut::<u8>()[..layout.size()])
            .ok_or(alloc::alloc::AllocError)
    }

    unsafe fn deallocate(&self, ptr: core::ptr::NonNull<u8>, layout: core::alloc::Layout) {
        let pg_cnt = (layout.size() - 1 + Constant::PAGE_SIZE) / Constant::PAGE_SIZE;
        let start_ppn = PhysAddr(ptr.as_ptr() as usize & !Constant::KERNEL_ADDR_SPACE.start).floor();
        FrameAllocatorHal::dealloc(self, start_ppn..start_ppn+pg_cnt);
    }
}

/// initiate the frame allocator using `ekernel` and `MEMORY_END`
pub fn init_frame_allocator() {
    extern "C" {
        fn ekernel();
    }

    FRAME_ALLOCATOR.lock().init(
        PhysAddr::from(ekernel as usize & !Constant::KERNEL_ADDR_SPACE.start)..PhysAddr::from(hal::board::ram_end()),
    );
}

/// Best effort only. Keep 32 MiB for demand faults and never enter reclaim
/// or drop a frame while the allocator is locked.
pub(crate) fn reserve_fault_frames(slots: &mut [Option<FrameTracker>]) {
    let mut allocator = FRAME_ALLOCATOR.lock();
    let count = slots.len().min(allocator.last.saturating_sub(8192));
    // Consume the cache from the top, then carve the fresh suffix with
    // one accounting update. Unused trackers still drop outside the lock.
    let cached = allocator.cache_len.min(count);
    let split = allocator.cache_len - cached;
    for (slot, &n) in slots.iter_mut().zip(allocator.free_cache[split..allocator.cache_len].iter().rev()) {
        *slot = Some(FrameTracker::new_in(PhysPageNum(n)..PhysPageNum(n + 1), FrameAllocator));
    }
    allocator.cache_len = split;
    let fresh = (count - cached).min(allocator.range.end.0 - allocator.next);
    let end = allocator.next + fresh;
    for (slot, n) in slots[cached..].iter_mut().zip(allocator.next..end) {
        *slot = Some(FrameTracker::new_in(PhysPageNum(n)..PhysPageNum(n + 1), FrameAllocator));
    }
    allocator.next = end;
    allocator.last -= cached + fresh;
    for slot in &mut slots[cached + fresh..count] {
        let Some(n) = allocator.take_one() else { break };
        *slot = Some(FrameTracker::new_in(PhysPageNum(n)..PhysPageNum(n + 1), FrameAllocator));
    }
}

/// Consume owners only after the caller has detached their mappings.
/// Shared releases (including the zero page and COW references) never
/// reach the free stack. Do not call Drop or the heap under the frame lock.
#[cfg(not(feature = "smp"))]
#[inline(never)]
pub(crate) fn release_detached(slots: &mut [Option<hal::util::smart_point::StrongArc<FrameTracker>>]) {
    const BATCH: usize = 32;
    let mut pages = [0usize; BATCH];
    let mut n = 0;
    for slot in slots {
        let Some(owner) = slot.take() else { continue };
        let Some(frame) = owner.into_inner() else { continue };
        // Unusual multi-page trackers keep the normal run-cache policy.
        if frame.range_ppn.end.0 != frame.range_ppn.start.0 + 1 { continue; }
        pages[n] = frame.leak().start.0;
        n += 1;
        if n == BATCH {
            return_singles(&pages);
            n = 0;
        }
    }
    if n != 0 { return_singles(&pages[..n]); }
}

// The slice consists of exclusively owned single frames transferred by
// release_detached. Account for the cached prefix once and use the normal
// bitmap fallback (including its accounting) for the uncached suffix.
#[cfg(not(feature = "smp"))]
fn return_singles(pages: &[usize]) {
    let mut a = FRAME_ALLOCATOR.lock();
    let start = a.cache_len;
    let count = pages.len().min(FRAME_CACHE_CAP - start);
    a.free_cache[start..start + count].copy_from_slice(&pages[..count]);
    a.cache_len += count;
    a.last += count;
    for &page in &pages[count..] {
        a.return_to_bitmap(PhysPageNum(page), 1);
    }
}

/// Managed page count and currently unallocated pages from the same snapshot.
pub fn frame_counts() -> (usize, usize) {
    let allocator = FRAME_ALLOCATOR.lock();
    (allocator.total, allocator.last)
}

/// No reclaim, no page table allocation and no use of the demand
/// reserve. Check the watermark and take the page under the same lock.
#[inline(always)]
pub(crate) fn try_private_frame() -> Option<FrameTracker> {
    let mut a = FRAME_ALLOCATOR.lock();
    if a.last <= 16384 { return None; }
    let n = a.take_one()?;
    Some(FrameTracker::new_in(PhysPageNum(n)..PhysPageNum(n + 1), FrameAllocator))
}

// A fragment of the free stack can contain adjacent pages returned
// either individually or as a range. Accept both orders. Move only
// the few unrelated pages at the top, without searching the bitmap.
impl BitMapFrameAllocator {
    #[inline]
    fn cached_run(&mut self, pages: usize, skip: usize) -> Option<usize> {
        let end = self.cache_len.checked_sub(skip)?;
        let start = end.checked_sub(pages)?;
        let lo = self.free_cache[start].min(self.free_cache[end - 1]);
        let seq = &self.free_cache[start..end];
        if !seq.iter().copied().eq(lo..lo + pages)
            && !seq.iter().rev().copied().eq(lo..lo + pages) {
            return None;
        }
        if skip > 0 {
            self.free_cache.copy_within(end..self.cache_len, start);
        }
        self.cache_len -= pages;
        Some(lo)
    }

    #[inline(never)]
    fn find_short_run(&mut self, pages: usize) -> Option<usize> {
        if let Some(n) = self.cached_run(pages, 0) { return Some(n); }
        if self.next + pages <= self.range.end.0 {
            let n = self.next;
            self.next += pages;
            return Some(n);
        }
        if let Some(n) = (1..=8).find_map(|skip| self.cached_run(pages, skip)) {
            return Some(n);
        }
        self.refill_short_runs(pages)
    }

    // When the virgin suffix is exhausted, a non-contiguous top of the
    // single-page stack need not force every file into individual Page
    // allocations. Sample at most eight free spans. Withdraw a batch
    // from one span, with a hard bound on bitmap work under the lock.
    // The first run goes to the caller, which debits last once. Others
    // only move from the bitmap to the free-run stack and stay available
    // to split_run/drain_runs. The cursor is a search hint, never an owner.
    #[inline(never)]
    fn refill_short_runs(&mut self, pages: usize) -> Option<usize> {
        let i = pages - 2;
        debug_assert!(self.run_len[i] == 0);
        let limit = self.range.end.0 - self.range.start.0;
        for _ in 0..8 {
            let Some(base) = self.inner.next(self.run_cursor) else {
                if self.run_cursor == 0 { return None; }
                self.run_cursor = 0;
                continue;
            };
            let mut end = base + 1;
            let stop = (base + 16 * pages).min(limit);
            while end < stop && self.inner.test(end) { end += 1; }
            let count = (end - base) / pages;
            self.run_cursor = if end >= limit { 0 } else { end + 1 };
            if count == 0 { continue; }
            let used_end = base + count * pages;
            self.inner.remove(base..used_end);
            self.run_cursor = used_end;
            for j in 1..count {
                self.runs[i][j - 1] = (base + j * pages) as u32;
            }
            self.run_len[i] = count - 1;
            return Some(self.range.start.0 + base);
        }
        None
    }

    // All runs are also available to regular allocations. Never strand
    // pages here when the single-page stack or bitmap is exhausted.
    #[inline(never)]
    fn split_run(&mut self) -> Option<usize> {
        for i in 0..3 {
            if self.run_len[i] != 0 {
                self.run_len[i] -= 1;
                let start = self.range.start.0 + self.runs[i][self.run_len[i]] as usize;
                // Only called with an empty single-frame stack.
                for j in 0..=i {
                    self.free_cache[j] = start + j + 1;
                }
                self.cache_len = i + 1;
                return Some(start);
            }
        }
        None
    }

    #[inline(never)]
    fn drain_runs(&mut self) {
        for i in 0..3 {
            for &n in &self.runs[i][..self.run_len[i]] {
                assert!(self.inner.dealloc_contiguous(n as usize, i + 2));
            }
            self.run_len[i] = 0;
        }
    }
}

// Optional storage for short writes. Avoid reclaim and leave at least
// 64 MiB available. A miss uses the ordinary page-at-a-time path.
#[inline(always)]
pub(crate) fn try_short_run(pages: usize) -> Option<FrameTracker> {
    let mut a = FRAME_ALLOCATOR.lock();
    if !(1..=4).contains(&pages) || a.last < 16384 + pages { return None; }
    let start = if pages == 1 {
        // Never search the bitmap here. Short allocations all debit last
        // once below, including a fragment split off a longer free run.
        if a.cache_len != 0 {
            a.cache_len -= 1;
            a.free_cache[a.cache_len]
        } else if a.next < a.range.end.0 {
            let n = a.next;
            a.next += 1;
            n
        } else {
            a.split_run()?
        }
    } else if a.run_len[pages - 2] != 0 {
        let i = pages - 2;
        a.run_len[i] -= 1;
        a.range.start.0 + a.runs[i][a.run_len[i]] as usize
    } else {
        a.find_short_run(pages)?
    };
    a.last -= pages;
    Some(FrameTracker::new_in(PhysPageNum(start)..PhysPageNum(start + pages), FrameAllocator))
}

/// allocate frames
pub fn frames_alloc(size: usize) -> Option<FrameTracker> {
    FrameAllocator
        .alloc(size)
        .map(|ppn| {
            FrameTracker::new_in(ppn, FrameAllocator)
        })
}

/// allocate frames and clean
pub fn frames_alloc_clean(size: usize) -> Option<FrameTracker> {
    frames_alloc(size).map(|f| {
        crate::utils::fast_zero(f.range_ppn.get_slice_mut());
        f
    })
}

/// deallocate frames
pub fn frames_dealloc(range_ppn: Range<PhysPageNum>) {
    if range_ppn.clone().count() > 0 {
        FrameAllocator.dealloc(range_ppn);
    }
}

#[allow(unused)]
/// a simple test for frame allocator
pub fn frame_allocator_test() {
    let mut v: Vec<FrameTracker> = Vec::new();
    for i in 0..5 {
        let frame = frames_alloc(1).unwrap();
        // println!("{:?}", frame);
        v.push(frame);
    }
    v.clear();
    for i in 0..5 {
        let frame = frames_alloc(1).unwrap();
        // println!("{:?}", frame);
        v.push(frame);
    }
    drop(v);
    println!("frame_allocator_test passed!");
}

/// Move a uniquely owned private run straight back to the same allocator.
/// Consuming the tracker prevents a second return through Drop.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn release_private(run: FrameTracker) {
    FrameAllocator.dealloc(run.leak());
}
