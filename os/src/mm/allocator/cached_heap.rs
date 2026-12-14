//! Bounded reuse of small blocks under the kernel heap's existing lock.
use buddy_system_allocator::Heap;
use core::{alloc::Layout, ptr::NonNull};

const DEPTH: usize = 16;
const MIN_ORDER: usize = core::mem::size_of::<usize>().trailing_zeros() as usize;
const CLASSES: usize = 15 - MIN_ORDER; // through 16 KiB, < 512 KiB retained

pub(super) struct CachedHeap {
    buddy: Heap,
    slots: [[usize; DEPTH]; CLASSES],
    counts: [usize; CLASSES],
}

impl CachedHeap {
    pub(super) const fn empty() -> Self {
        Self {
            buddy: Heap::empty(),
            slots: [[0; DEPTH]; CLASSES],
            counts: [0; CLASSES],
        }
    }

    pub(super) unsafe fn init(&mut self, start: usize, bytes: usize) {
        self.buddy.init(start, bytes);
    }

    // Normalize both size and alignment on *both* sides of the buddy API.
    // Otherwise two users of one size class can unbalance its statistics.
    fn class(layout: Layout) -> Option<usize> {
        let size = layout.size().max(layout.align()).max(1 << MIN_ORDER);
        if size > 1 << 14 {
            return None;
        }
        Some(size.next_power_of_two().trailing_zeros() as usize - MIN_ORDER)
    }

    fn layout(class: usize) -> Layout {
        let size = 1 << (class + MIN_ORDER);
        Layout::from_size_align(size, size).unwrap()
    }

    fn pop(&mut self, class: usize) -> Option<NonNull<u8>> {
        let count = &mut self.counts[class];
        if *count == 0 {
            return None;
        }
        *count -= 1;
        NonNull::new(self.slots[class][*count] as *mut u8)
    }

    #[cold]
    fn drain(&mut self) {
        for class in 0..CLASSES {
            while let Some(ptr) = self.pop(class) {
                self.buddy.dealloc(ptr, Self::layout(class));
            }
        }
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
            self.drain();
            self.buddy.alloc(layout)
        })
    }

    pub(super) unsafe fn dealloc(&mut self, ptr: NonNull<u8>, mut layout: Layout) {
        if let Some(class) = Self::class(layout) {
            let count = &mut self.counts[class];
            if *count < DEPTH {
                self.slots[class][*count] = ptr.as_ptr() as usize;
                *count += 1;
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
}
