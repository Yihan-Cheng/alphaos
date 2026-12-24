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
        let size = layout.size().max(layout.align()).max(1 << MIN_ORDER);
        if size > 1 << 14 {
            return None;
        }
        Some(size.next_power_of_two().trailing_zeros() as usize - MIN_ORDER)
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

    // Partition by the high address bits until each group spans at most
    // 4096 block indices. 64 buckets per level, at most nine levels on
    // 64-bit machines. No heap allocation while holding the allocator lock.
    #[inline(never)]
    fn group_free(&mut self, class: usize, head: usize, bits: usize) {
        let order = class + MIN_ORDER;
        if bits <= order + 12 {
            self.merge_group(class, head);
            return;
        }
        let shift = bits - 6;
        let mut groups = [0usize; 64];
        let mut node = head;
        while node != 0 {
            let bucket = (node >> shift) & 63;
            // SAFETY: this detached list consists of free, word-aligned blocks.
            let link = unsafe { &mut *(node as *mut usize) };
            let next = *link;
            *link = groups[bucket];
            groups[bucket] = node;
            node = next;
        }
        for &head in &groups {
            if head != 0 {
                self.group_free(class, head, shift);
            }
        }
    }

    #[inline(never)]
    fn merge_group(&mut self, class: usize, mut node: usize) {
        // All addresses share the bits above this 4096-block region.
        // Each aligned buddy pair lies within one 64-bit word.
        let order = class + MIN_ORDER;
        let base = (node >> order) & !4095;
        let mut map = [0u64; 64];
        while node != 0 {
            let index = (node >> order) - base;
            map[index / 64] |= 1 << (index % 64);
            node = unsafe { *(node as *const usize) };
        }
        for (i, &bits) in map.iter().enumerate() {
            // Even positions whose next bit is set are aligned buddy pairs.
            let pairs = bits & (bits >> 1) & 0x5555_5555_5555_5555;
            let singles = bits & !(pairs | (pairs << 1));
            let promoted = pairs.count_ones() as usize;
            self.counts[class] -= promoted * 2;
            self.counts[class + 1] += promoted;
            for (dst, mut mask) in [(class, singles), (class + 1, pairs)] {
                while mask != 0 {
                    let node = (base + i * 64 + mask.trailing_zeros() as usize) << order;
                    // SAFETY: every bit originates from a free block. A pair
                    // reuses only the lower, doubly aligned block's link.
                    unsafe { *(node as *mut usize) = self.heads[dst]; }
                    self.heads[dst] = node;
                    mask &= mask - 1;
                }
            }
        }
    }

    #[cold]
    fn merge_cached(&mut self) {
        // Combining two normalized layouts preserves the sum of user and
        // actual sizes charged by buddy_system_allocator 0.6.0.
        for class in 0..CLASSES - 1 {
            if self.counts[class] < 2 {
                continue;
            }
            let head = core::mem::take(&mut self.heads[class]);
            let mut varying = 0;
            let mut node = head;
            // Scan only the address bits that vary within this class.
            while node != 0 {
                varying |= head ^ node;
                node = unsafe { *(node as *const usize) };
            }
            self.group_free(class, head, (usize::BITS - varying.leading_zeros()) as usize);
        }
    }

    // Try existing large blocks first. A buddy lookup can walk the entire
    // free list. Once a smaller class has 1024 blocks (32 retry batches),
    // combine cached buddies before doing more individual lookups.
    #[cold]
    fn drain_for(&mut self, needed: Layout) -> Result<NonNull<u8>, ()> {
        let mut merged = false;
        let mut class = CLASSES;
        while class != 0 {
            class -= 1;
            let layout = Self::layout(class);
            if !merged
                && class + 1 < CLASSES
                && self.counts[class] >= 1024
                && layout.size() < needed.size().max(needed.align())
            {
                self.merge_cached();
                merged = true;
                class = CLASSES;
                continue;
            }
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

    pub(super) fn alloc(&mut self, mut layout: Layout) -> Result<NonNull<u8>, ()> {
        if let Some(class) = Self::class(layout) {
            if let Some(ptr) = self.pop(class) {
                return Ok(ptr);
            }
            layout = Self::layout(class);
        }
        self.buddy.alloc(layout).or_else(|_| {
            // Let the buddy coalesce cached neighbors before reporting OOM.
            self.drain_for(layout)
        })
    }

    pub(super) unsafe fn dealloc(&mut self, ptr: NonNull<u8>, mut layout: Layout) {
        if let Some(class) = Self::class(layout) {
            if self.counts[class] < class_cap(class) {
                let addr = ptr.as_ptr() as usize;
                *(addr as *mut usize) = self.heads[class];
                self.heads[class] = addr;
                self.counts[class] += 1;
                return;
            }
            layout = Self::layout(class);
        }
        self.buddy.dealloc(ptr, layout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        unsafe { heap.dealloc(first, a); }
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

    #[test]
    fn pressure_merges_only_free_buddies() {
        const BYTES: usize = 128 * 1024;
        #[repr(align(131072))]
        struct Pool([u8; BYTES]);
        let mut pool = Pool([0; BYTES]);
        let mut heap = CachedHeap::empty();
        let base = pool.0.as_mut_ptr() as usize;
        unsafe { heap.init(base, BYTES); }
        let small = Layout::from_size_align(11, 16).unwrap();
        let mut blocks = Vec::new();
        for _ in 0..BYTES / 16 {
            let p = heap.alloc(small).unwrap();
            unsafe { p.as_ptr().write_bytes(0x5a, small.size()); }
            blocks.push(p);
        }

        // An odd stride permutes this power-of-two set. Leave alternating
        // live blocks in the low half. Only the high half can be coalesced.
        let mut live = Vec::new();
        for i in 0..blocks.len() {
            let p = blocks[i * 73 % blocks.len()];
            let offset = p.as_ptr() as usize - base;
            if offset < BYTES / 2 && offset & 16 != 0 {
                live.push(p);
            } else {
                unsafe { heap.dealloc(p, small); }
            }
        }
        let large = Layout::from_size_align(49153, BYTES / 2).unwrap();
        let p = heap.alloc(large).unwrap();
        assert_eq!(p.as_ptr() as usize, base + BYTES / 2);
        assert!(heap.alloc(large).is_err());
        unsafe { heap.dealloc(p, large); }
        for p in live {
            let bytes = unsafe { core::slice::from_raw_parts(p.as_ptr(), small.size()) };
            assert!(bytes.iter().all(|&byte| byte == 0x5a));
            unsafe { heap.dealloc(p, small); }
        }
        let whole = Layout::from_size_align(BYTES, BYTES).unwrap();
        let p = heap.alloc(whole).unwrap();
        assert_eq!(p.as_ptr() as usize, base);
        unsafe { heap.dealloc(p, whole); }
        assert_eq!(heap.buddy.stats_alloc_actual(), 0);
        assert_eq!(heap.buddy.stats_alloc_user(), 0);
    }
}
