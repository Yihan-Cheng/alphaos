// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
mod cached_heap;
mod frame_allocator;
pub(crate) mod heap_allocator;
pub(crate) use frame_allocator::{reserve_fault_frames, try_private_frame, try_short_run, try_page_owner};
#[cfg(not(feature = "smp"))]
pub(crate) use frame_allocator::{owner_pool_empty, replenish_heap_owners, take_owner_run, take_cached_owner, exit_scrub_budget, release_exited, release_detached, release_private, prime_clean_pages, scrub_idle_page};
mod slab_allocator;

#[allow(unused)]
pub use frame_allocator::{frame_counts, FrameAllocator, init_frame_allocator, frames_alloc, frames_alloc_clean, frames_dealloc};
#[allow(unused)]
pub use heap_allocator::{handle_alloc_error, init_heap, HeapAllocator};
#[allow(unused)]
pub use slab_allocator::{SlabAllocator, SlabCache};

/// next power of two
#[cfg(target_pointer_width="32")]
pub const fn next_power_of_two(mut x: usize) -> usize {
    if x == 0 {
        return 1
    }
    x -= 1;
    x |= x >> 1;
    x |= x >> 2;
    x |= x >> 4;
    x |= x >> 8;
    x |= x >> 16;
    return x+1;
}

/// next power of two
#[cfg(target_pointer_width="64")]
pub const fn next_power_of_two(mut x: usize) -> usize {
    if x == 0 {
        return 1
    }
    x -= 1;
    x |= x >> 1;
    x |= x >> 2;
    x |= x >> 4;
    x |= x >> 8;
    x |= x >> 16;
    x |= x >> 32;
    return x+1;
}

/// log2
pub fn log2(x: usize) -> usize {
    (size_of::<usize>() << 3) - 1 - (x.leading_zeros() as usize)
}
