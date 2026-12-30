use alphaos::mm::align_up;
#[test]
fn page_boundaries_are_preserved() {
    assert_eq!(align_up(0, 4096), Some(0));
    assert_eq!(align_up(4096, 4096), Some(4096));
    assert_eq!(align_up(4097, 4096), Some(8192));
}
#[test]
fn invalid_alignment_and_overflow_are_rejected() {
    assert_eq!(align_up(1, 0), None);
    assert_eq!(align_up(1, 3), None);
    assert_eq!(align_up(usize::MAX, 4096), None);
    assert_eq!(align_up(usize::MAX, 1), Some(usize::MAX));
}
#[test]
fn alignment_is_minimal_and_idempotent() {
    for n in 0..20000 {
        let aligned = align_up(n, 4096).unwrap();
        assert_eq!(aligned % 4096, 0);
        assert!(aligned >= n && aligned - n < 4096);
        assert_eq!(align_up(aligned, 4096), Some(aligned));
    }
}

extern crate alloc;
mod utils {
    pub fn fast_copy(dst: &mut [u8], src: &[u8]) {
        dst.copy_from_slice(src);
    }
}
#[path = "../../os/src/utils/ring_buffer.rs"]
mod ring_buffer;

#[test]
fn wrapped_stream_growth_preserves_fifo_and_limit() {
    let mut ring = ring_buffer::RingBuffer::stream(13, 4);
    assert_eq!(ring.write(b"abcd"), 4);
    assert!(!ring.is_full());
    assert_eq!(ring.dequeue(), Some(b'a'));
    assert_eq!(ring.enqueue(b'e'), Some(()));
    assert_eq!(ring.write(b"fgh"), 3);
    assert_eq!(ring.write(b"ijklmnopq"), 6);
    assert!(ring.is_full());
    assert_eq!(ring.enqueue(0), None);
    let mut dst = [0xaa; 15];
    assert_eq!(ring.read(&mut dst), 13);
    assert_eq!(&dst[..13], b"bcdefghijklmn");
    assert_eq!(&dst[13..], &[0xaa; 2]);
    assert!(ring.is_empty());
}

#[test]
fn fixed_and_growing_rings_match_a_bounded_queue() {
    for mut ring in [
        ring_buffer::RingBuffer::new(4097),
        ring_buffer::RingBuffer::stream(4097, 16),
    ] {
        let mut expected = std::collections::VecDeque::<u8>::new();
        let mut seed = 23u32;
        for i in 0..3000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let size = (seed as usize >> 16) % 1100;
            if seed & 4 == 0 {
                let src: Vec<_> = (0..size).map(|j| (i + j) as u8).collect();
                let n = size.min(4097 - expected.len());
                assert_eq!(ring.write(&src), n);
                expected.extend(&src[..n]);
            } else {
                let mut dst = vec![0; size];
                let n = size.min(expected.len());
                assert_eq!(ring.read(&mut dst), n);
                assert!(dst[..n].iter().copied().eq(expected.drain(..n)));
            }
            assert_eq!(ring.len(), expected.len());
            assert_eq!(ring.is_full(), expected.len() == 4097);
        }
    }
}

#[path = "../../os/src/mm/allocator/cached_heap.rs"]
mod cached_heap;

#[cfg(not(feature = "smp"))]
#[test]
fn resident_send_never_grows_or_partially_commits() {
    // Exercise every head, occupied length and request length, including
    // a full queue, wrapped writes and a larger logical growth limit.
    for size in 1..=12 {
        for head in 0..size {
            for used in 1..=size {
                for n in 0..=size + 1 {
                    let mut ring = ring_buffer::RingBuffer::stream(size * 2, size);
                    let initial: Vec<u8> = (0..size as u8).collect();
                    let payload = vec![0xf1; n];
                    let mut output = vec![0xcc; size + 1];
                    assert_eq!(ring.write(&initial), size);
                    assert_eq!(ring.read(&mut output[..head]), head);
                    assert_eq!(ring.write(&initial[..head]), head);
                    // Drain from the front to cover every physical position.
                    assert_eq!(ring.read(&mut output[..size - used]), size - used);
                    let mut expected = initial[head..].to_vec();
                    expected.extend_from_slice(&initial[..head]);
                    expected.drain(..size - used);
                    let fits = n <= size - used;
                    assert_eq!(ring.write_resident(&payload), fits.then_some(n));
                    if fits { expected.extend_from_slice(&payload); }
                    output.fill(0xcc);
                    assert_eq!(ring.read(&mut output), expected.len());
                    assert_eq!(&output[..expected.len()], expected.as_slice());
                    assert_eq!(output[expected.len()], 0xcc);
                    assert_eq!(ring.write_resident(&vec![0; size + 1]), None);
                    assert!(ring.is_empty());
                }
            }
        }
    }
}
