//! Bounded reuse of small blocks under the kernel heap's existing lock.
use buddy_system_allocator::Heap;
use core::{alloc::Layout, ptr::NonNull};

const MIN_ORDER: usize = core::mem::size_of::<usize>().trailing_zeros() as usize;
const CLASSES: usize = 15 - MIN_ORDER; // 8 B through 16 KiB

#[inline(always)]
const fn class_cap(class: usize) -> usize {
    let size = 1usize << (class + MIN_ORDER);
    if size <= 512 {
        // Never spill small blocks into buddy_system_allocator::dealloc (O(N^2)
        // coalescing scan on 100k-file lat_fs bursts). Memory pressure is
        // handled incrementally on demand by drain_for().
        usize::MAX
    } else if size <= 4096 {
        4096
    } else {
        64
    }
}

// Index by the number of 8-byte units minus one. For larger blocks
// reuse the same table with 256-byte units, shifting by five classes.
// This avoids synthesizing clz/ctz on RV64 without the Zbb extension.
const ORDER: [u8; 256] = {
    let mut entries = [0; 256];
    let mut i = 1usize;
    while i < entries.len() {
        entries[i] = (usize::BITS - i.leading_zeros()) as u8;
        i += 1;
    }
    entries
};

pub(super) struct CachedHeap {
    buddy: Heap,
    /// Intrusive singly-linked free list heads per power-of-two size class.
    /// Every cached block is at least `size_of::<usize>()` bytes and aligned,
    /// so its first word stores the next pointer while free.
    heads: [usize; CLASSES],
    counts: [usize; CLASSES],
}

impl CachedHeap {
    pub(super) const fn empty() -> Self {
        Self {
            buddy: Heap::empty(),
            heads: [0; CLASSES],
            counts: [0; CLASSES],
        }
    }

    pub(super) unsafe fn init(&mut self, start: usize, bytes: usize) {
        self.buddy.init(start, bytes);
    }

    // Normalize both size and alignment on *both* sides of the buddy API.
    // Otherwise two users of one size class can unbalance its statistics.
    #[inline(always)]
    fn class(layout: Layout) -> Option<usize> {
        // Alignment is nonzero, and the first bucket already rounds up
        // to a machine word. Resolve small objects with a single lookup.
        let last = layout.size().max(layout.align()) - 1;
        if last < 256 << MIN_ORDER {
            return Some(ORDER[last >> MIN_ORDER] as usize);
        }
        if last < 1 << 14 {
            return Some(5 + ORDER[last >> (MIN_ORDER + 5)] as usize);
        }
        None
    }

    #[inline(always)]
    fn layout(class: usize) -> Layout {
        let size = 1 << (class + MIN_ORDER);
        Layout::from_size_align(size, size).unwrap()
    }

    #[inline(always)]
    fn pop(&mut self, class: usize) -> Option<NonNull<u8>> {
        let head = self.heads[class];
        if head == 0 {
            return None;
        }
        let next = unsafe { *(head as *const usize) };
        self.heads[class] = next;
        self.counts[class] -= 1;
        NonNull::new(head as *mut u8)
    }

    /// Incrementally return cached blocks to the buddy allocator, largest classes
    /// first, retrying `needed` every 32 blocks so large allocations (e.g. hackbench
    /// RingBuffers) succeed in microseconds without dumping 80k small blocks.
    #[cold]
    fn drain_for(&mut self, needed: Layout) -> Result<NonNull<u8>, ()> {
        for class in (0..CLASSES).rev() {
            let layout = Self::layout(class);
            let mut returned = 0usize;
            while let Some(ptr) = self.pop(class) {
                self.buddy.dealloc(ptr, layout);
                returned += 1;
                if returned & 31 == 0 {
                    if let Ok(ptr) = self.buddy.alloc(needed) {
                        return Ok(ptr);
                    }
                }
            }
            if returned != 0 {
                if let Ok(ptr) = self.buddy.alloc(needed) {
                    return Ok(ptr);
                }
            }
        }
        self.buddy.alloc(needed)
    }

    // Buddy includes every free list in its allocated count. Only need
    // to walk those lists' counters when this upper bound reaches the
    // caller's threshold, even on kernels with a larger heap.
    #[inline]
    pub(super) fn live_below(&self, limit: usize) -> bool {
        let allocated = self.buddy.stats_alloc_actual();
        if allocated < limit { return true; }
        let cached: usize = self.counts.iter().enumerate()
            .map(|(i, n)| n << (i + MIN_ORDER)).sum();
        allocated.saturating_sub(cached) < limit
    }

    #[inline(always)]
    pub(super) fn alloc(&mut self, layout: Layout) -> Result<NonNull<u8>, ()> {
        if let Some(class) = Self::class(layout) {
            if let Some(ptr) = self.pop(class) {
                return Ok(ptr);
            }
            return self.refill(class);
        }
        self.alloc_buddy(layout)
    }

    #[inline(never)]
    fn refill(&mut self, class: usize) -> Result<NonNull<u8>, ()> {
        let layout = Self::layout(class);
        // Refill a hot small class from one aligned buddy block. Each
        // piece is itself a normalized buddy block. drain_for returns
        // them individually, with the same total actual and user bytes.
        if layout.size() <= 512 {
            let batch = Layout::from_size_align(4096, 4096).unwrap();
            if let Ok(block) = self.buddy.alloc(batch) {
                let base = block.as_ptr() as usize;
                let size = layout.size();
                let mut head = 0usize;
                for offset in (size..batch.size()).step_by(size).rev() {
                    unsafe { *((base + offset) as *mut usize) = head; }
                    head = base + offset;
                }
                self.heads[class] = head;
                self.counts[class] = batch.size() / size - 1;
                return Ok(block);
            }
        }
        self.alloc_buddy(layout)
    }

    #[inline(never)]
    fn alloc_buddy(&mut self, layout: Layout) -> Result<NonNull<u8>, ()> {
        self.buddy.alloc(layout).or_else(|_| {
            // Let the buddy coalesce cached neighbors before reporting OOM.
            self.drain_for(layout)
        })
    }

    #[inline(always)]
    unsafe fn push(&mut self, ptr: NonNull<u8>, class: usize) {
        *ptr.as_ptr().cast::<usize>() = self.heads[class];
        self.heads[class] = ptr.as_ptr() as usize;
        self.counts[class] += 1;
    }

    #[inline(always)]
    pub(super) unsafe fn dealloc(&mut self, ptr: NonNull<u8>, layout: Layout) {
        // Tiny objects have no spill threshold. Move the larger-layout
        // checks and buddy calls outside the IRQ-masked fast path's body.
        let last = layout.size().max(layout.align()) - 1;
        if last < 512 {
            self.push(ptr, ORDER[last >> MIN_ORDER] as usize);
        } else {
            self.dealloc_large(ptr, layout);
        }
    }

    #[inline(never)]
    unsafe fn dealloc_large(&mut self, ptr: NonNull<u8>, mut layout: Layout) {
        if let Some(class) = Self::class(layout) {
            if self.counts[class] < class_cap(class) {
                return self.push(ptr, class);
            }
            layout = Self::layout(class);
        }
        self.free_buddy(ptr, layout);
    }

    #[inline(never)]
    unsafe fn free_buddy(&mut self, ptr: NonNull<u8>, layout: Layout) {
        self.buddy.dealloc(ptr, layout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_matches_buddy_for_all_cached_sizes() {
        for order in 0..=15 {
            let align = 1usize << order;
            for size in 0..=16385 {
                let layout = Layout::from_size_align(size, align).unwrap();
                let padded = size.max(align).max(1 << MIN_ORDER).next_power_of_two();
                let expected = (padded <= 16384).then_some(padded.trailing_zeros() as usize - MIN_ORDER);
                assert_eq!(CachedHeap::class(layout), expected);
            }
        }
    }

    #[test]
    fn reuse_alignment_and_pressure() {
        #[repr(align(65536))]
        struct Pool([u8; 65536]);
        let mut pool = Pool([0; 65536]);
        let mut heap = CachedHeap::empty();
        unsafe { heap.init(pool.0.as_mut_ptr() as usize, pool.0.len()); }
        let a = Layout::from_size_align(27, 1).unwrap();
        let b = Layout::from_size_align(1, 32).unwrap();
        let first = heap.alloc(a).unwrap();
        // One live 32-byte block in a batch of cached peers.
        assert!(!heap.live_below(32));
        assert!(heap.live_below(33));
        unsafe { heap.dealloc(first, a); }
        assert!(heap.live_below(1));
        let reused = heap.alloc(b).unwrap();
        assert_eq!(first, reused);
        assert_eq!(reused.as_ptr() as usize % 32, 0);
        unsafe { heap.dealloc(reused, b); }
        let mut live = Vec::new();
        for i in 1..=64 {
            let layout = Layout::from_size_align(i, 8).unwrap();
            let block = heap.alloc(layout).unwrap();
            unsafe { block.as_ptr().write_bytes(i as u8, i); }
            live.push((block, layout));
        }
        for (ptr, layout) in live {
            assert_eq!(unsafe { ptr.as_ptr().read() }, layout.size() as u8);
            unsafe { heap.dealloc(ptr, layout); }
        }
        let all = Layout::from_size_align(65536, 65536).unwrap();
        let ptr = heap.alloc(all).unwrap();
        assert!(heap.alloc(a).is_err());
        unsafe { heap.dealloc(ptr, all); }
        assert_eq!(heap.buddy.stats_alloc_user(), 0);
    }
}
