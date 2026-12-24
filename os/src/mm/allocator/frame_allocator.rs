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
const FRAME_CACHE_CAP: usize = 8192;

/// Bitmap Frame Allocator, the supported maximum memory space is 64GiB
struct BitMapFrameAllocator {
    range: Range<PhysPageNum>,
    align_log2: usize,
    inner: bitmap_allocator::BitAlloc16M,
    total: usize,
    last: usize,
    /// O(1) hot LIFO cache for single-page allocations/frees
    free_cache: [usize; FRAME_CACHE_CAP],
    cache_len: usize,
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
        self.inner.insert(beg..end);
    }
    
    fn alloc_contiguous(&mut self, size: usize, align_log2: usize) -> Option<Range<PhysPageNum>> {
        if size == 1 && align_log2 == 0 && self.cache_len > 0 {
            self.cache_len -= 1;
            let ppn = self.free_cache[self.cache_len];
            self.last -= 1;
            return Some(PhysPageNum(ppn)..PhysPageNum(ppn + 1));
        }
        if align_log2 > self.align_log2 {
            log::warn!("BitMapFrameAllocator cannot support align to {:#x}", 1 << align_log2);
        }
        // Use the bitmap summary tree directly for ordinary page faults.
        let mut allocation = if size == 1 && align_log2 == 0 {
            self.inner.alloc()
        } else {
            self.inner.alloc_contiguous(None, size, align_log2)
        };
        if allocation.is_none() && self.cache_len > 0 {
            // Flush hot single-page cache back to bitmap to satisfy contiguous/fallback alloc.
            let base = self.range.start.0;
            while self.cache_len > 0 {
                self.cache_len -= 1;
                let ppn = self.free_cache[self.cache_len];
                assert!(self.inner.dealloc(ppn - base));
            }
            allocation = if size == 1 && align_log2 == 0 {
                self.inner.alloc()
            } else {
                self.inner.alloc_contiguous(None, size, align_log2)
            };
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
    
    fn dealloc_contiguous(&mut self, range_ppn: Range<PhysPageNum>) {
        let size = range_ppn.end.0 - range_ppn.start.0;
        if size == 0 {
            return;
        }
        if size == 1 && self.cache_len < FRAME_CACHE_CAP {
            self.free_cache[self.cache_len] = range_ppn.start.0;
            self.cache_len += 1;
            self.last += 1;
            return;
        }
        let start = range_ppn.start.0 - self.range.start.0;
        if size == 1 {
            assert!(self.inner.dealloc(start));
        } else {
            assert!(self.inner.dealloc_contiguous(start, size));
        }
        self.last += size;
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
        if let Some(range) = FRAME_ALLOCATOR.lock().alloc_contiguous(cnt, align_log2) {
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
    for slot in slots {
        if allocator.last <= 8192 {
            break;
        }
        let Some(range) = allocator.alloc_contiguous(1, 0) else { break };
        *slot = Some(FrameTracker::new_in(range, FrameAllocator));
    }
}

/// Managed page count and currently unallocated pages from the same snapshot.
pub fn frame_counts() -> (usize, usize) {
    let allocator = FRAME_ALLOCATOR.lock();
    (allocator.total, allocator.last)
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
