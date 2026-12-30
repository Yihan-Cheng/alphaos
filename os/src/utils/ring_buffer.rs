// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! Bounded byte FIFO. Interrupt users keep fixed storage. Streams can start
//! small without changing their advertised maximum or the order of bytes.
#![allow(missing_docs)]

use alloc::{vec, vec::Vec};
use crate::utils::fast_copy;

pub struct RingBuffer {
    arr: Vec<u8>,
    head: usize,
    used: usize,
    limit: usize,
}

// Keep short synchronous transfers out of the general bulk-copy frame.
// Both slices have length n. Use byte copies even on unaligned user VAs.
#[inline(always)]
pub(crate) fn copy_segment(dst: &mut [u8], src: &[u8]) {
    // Pipe wakeups and byte-at-a-time callers need no size dispatch.
    if src.len() == 1 { dst[0] = src[0]; return; }
    // Route streams and complete cache lines before the other short
    // dispatch. The latter still require two aligned, disjoint slices.
    #[cfg(all(target_os = "none", not(feature = "smp")))]
    if (128..=crate::config::PAGE_SIZE).contains(&src.len()) {
        return super::copy_resident(dst, src);
    }
    if src.len() == 64 && (dst.as_ptr() as usize | src.as_ptr() as usize) & 7 == 0 {
        assert_eq!(dst.len(), 64);
        // SAFETY: the equal length, non-overlapping buffers cover all
        // eight words, including on CPUs without unaligned word access.
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr().cast::<u64>(), dst.as_mut_ptr().cast(), 8);
        }
        return;
    }
    match src.len() {
        2 => dst[..2].copy_from_slice(&src[..2]),
        4 => dst[..4].copy_from_slice(&src[..4]),
        8 => dst[..8].copy_from_slice(&src[..8]),
        // Partial cache lines. The aligned, disjoint slices permit
        // native word transfers even on strict-alignment machines.
        n if n >= 16 && n < 64 && (n | dst.as_ptr() as usize | src.as_ptr() as usize) & 7 == 0 => {
            assert_eq!(dst.len(), n);
            // SAFETY: each slice spans exactly n bytes. Both pointers
            // are word aligned and the loop only visits complete words.
            let src = src.as_ptr().cast::<u64>();
            let dst = dst.as_mut_ptr().cast::<u64>();
            // The two slices cannot overlap. Fixed-size copies avoid
            // conditional branches between consecutive word transfers.
            unsafe {
                match n {
                    32 => core::ptr::copy_nonoverlapping(src, dst, 4),
                    16 => core::ptr::copy_nonoverlapping(src, dst, 2),
                    _ => for i in 0..n / 8 { dst.add(i).write(src.add(i).read()); },
                }
            }
        }
        _ => fast_copy(dst, src),
    }
}

impl RingBuffer {
    pub fn new(len: usize) -> Self {
        Self::stream(len, len)
    }

    pub fn stream(limit: usize, initial: usize) -> Self {
        Self {
            arr: vec![0; initial.min(limit)],
            head: 0,
            used: 0,
            limit,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.used == 0
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.used == self.limit
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.used
    }

    #[cold]
    fn grow(&mut self, need: usize) {
        let size = need.next_power_of_two().min(self.limit);
        // On pressure, apply backpressure at the existing capacity. A full
        // queue can then make progress again as soon as the reader drains it.
        let mut next = Vec::new();
        if next.try_reserve_exact(size).is_err() {
            self.limit = self.arr.len();
            return;
        }
        // A wrapped stream has at most two live ranges. Copy them in
        // FIFO order instead of reallocating and rotating the whole ring.
        let first = self.used.min(self.arr.len() - self.head);
        next.extend_from_slice(&self.arr[self.head..self.head + first]);
        next.extend_from_slice(&self.arr[..self.used - first]);
        next.resize(size, 0);
        self.arr = next;
        self.head = 0;
    }

    #[inline(always)]
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        let n = self.used.min(buf.len());
        if n == 0 {
            return 0;
        }
        if self.head == 0 && n == self.used {
            copy_segment(&mut buf[..n], &self.arr[..n]);
            self.used = 0;
            return n;
        }
        // Streams often contain several complete adjacent messages.
        // Keep both full and partial contiguous reads out of the wrap path.
        let end = self.head + n;
        if end <= self.arr.len() {
            copy_segment(&mut buf[..n], &self.arr[self.head..end]);
            self.used -= n;
            self.head = if self.used == 0 || end == self.arr.len() { 0 } else { end };
            return n;
        }
        self.read_partial(buf, n)
    }

    #[inline(never)]
    fn read_partial(&mut self, buf: &mut [u8], n: usize) -> usize {
        let first = n.min(self.arr.len() - self.head);
        fast_copy(&mut buf[..first], &self.arr[self.head..self.head + first]);
        if first < n {
            fast_copy(&mut buf[first..n], &self.arr[..n - first]);
        }
        self.used -= n;
        self.head += n;
        if self.used == 0 {
            self.head = 0;
        } else if self.head >= self.arr.len() {
            self.head -= self.arr.len();
        }
        n
    }

    // A resident TCP send cannot allocate while IRQs are masked. Check
    // free space once, then commit all bytes or none. The byte vector's
    // length is always <= the logical limit, including after a failed grow.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn write_resident(&mut self, buf: &[u8]) -> Option<usize> {
        let cap = self.arr.len();
        let n = buf.len();
        if n > cap - self.used { return None; }
        if n == 0 { return Some(0); }
        let end = self.head + self.used;
        let tail = if end >= cap { end - cap } else { end };
        if tail + n <= cap {
            copy_segment(&mut self.arr[tail..tail + n], buf);
        } else {
            self.write_wrapped(tail, buf);
        }
        self.used += n;
        Some(n)
    }

    #[inline(never)]
    fn write_wrapped(&mut self, tail: usize, buf: &[u8]) {
        let first = self.arr.len() - tail;
        let (prefix, suffix) = buf.split_at(first);
        copy_segment(&mut self.arr[tail..], prefix);
        copy_segment(&mut self.arr[..suffix.len()], suffix);
    }

    #[inline]
    pub fn write(&mut self, buf: &[u8]) -> usize {
        self.write_inner(buf, false)
    }

    /// Do not expose a partial prefix on a full pipe or a failed grow.
    #[inline]
    pub(crate) fn write_atomic(&mut self, buf: &[u8]) -> usize {
        self.write_inner(buf, true)
    }

    #[inline(always)]
    fn write_inner(&mut self, buf: &[u8], atomic: bool) -> usize {
        // Draining the FIFO resets head to zero and allocated capacity
        // never exceeds the logical limit. A single check suffices here.
        if self.used == 0 && buf.len() <= self.arr.len() {
            copy_segment(&mut self.arr[..buf.len()], buf);
            self.used = buf.len();
            return self.used;
        }
        // After wrap the writable interval ends at head. Keep whole
        // messages on the contiguous path on either side of the ring.
        let cap = self.arr.len();
        let end = self.head + self.used;
        let (tail, stop) = if end >= cap { (end - cap, self.head) } else { (end, cap) };
        if buf.len() <= stop - tail {
            copy_segment(&mut self.arr[tail..tail + buf.len()], buf);
            self.used += buf.len();
            return buf.len();
        }
        self.write_tail(buf, atomic)
    }

    #[inline(never)]
    fn write_tail(&mut self, buf: &[u8], atomic: bool) -> usize {
        let room = self.limit - self.used;
        if atomic && buf.len() > room { return 0; }
        let mut n = buf.len().min(room);
        if self.used + n > self.arr.len() {
            self.grow(self.used + n);
            let allocated = self.arr.len() - self.used;
            if atomic && n > allocated { return 0; }
            n = n.min(allocated);
        }
        if n == 0 { return 0; }
        let mut tail = self.head + self.used;
        if tail >= self.arr.len() {
            tail -= self.arr.len();
        }
        if tail + n <= self.arr.len() {
            copy_segment(&mut self.arr[tail..tail + n], &buf[..n]);
        } else {
            self.write_wrapped(tail, &buf[..n]);
        }
        self.used += n;
        n
    }

    pub fn dequeue(&mut self) -> Option<u8> {
        let mut byte = [0];
        (self.read(&mut byte) == 1).then_some(byte[0])
    }

    pub fn enqueue(&mut self, byte: u8) -> Option<()> {
        (self.write(&[byte]) == 1).then_some(())
    }
}
