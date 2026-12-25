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

    /// Reserve a complete atomic write before exposing any bytes.
    #[inline]
    pub(crate) fn ensure_room(&mut self, len: usize) -> bool {
        if len > self.limit - self.used { return false; }
        if self.used + len > self.arr.len() { self.grow(self.used + len); }
        self.used + len <= self.arr.len()
    }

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

    #[inline]
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        let n = self.used.min(buf.len());
        if n == 0 {
            return 0;
        }
        if self.head == 0 && n == self.used {
            if n <= 8 {
                unsafe { core::ptr::copy_nonoverlapping(self.arr.as_ptr(), buf.as_mut_ptr(), n); }
            } else {
                fast_copy(&mut buf[..n], &self.arr[..n]);
            }
            self.used = 0;
            return n;
        }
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

    #[inline]
    pub fn write(&mut self, buf: &[u8]) -> usize {
        let mut n = buf.len().min(self.limit - self.used);
        if self.used + n > self.arr.len() {
            self.grow(self.used + n);
            n = n.min(self.arr.len() - self.used);
        }
        if n == 0 {
            return 0;
        }
        if self.used == 0 {
            if n <= 8 {
                unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), self.arr.as_mut_ptr(), n); }
            } else {
                fast_copy(&mut self.arr[..n], &buf[..n]);
            }
            self.head = 0;
            self.used = n;
            return n;
        }
        let mut tail = self.head + self.used;
        if tail >= self.arr.len() {
            tail -= self.arr.len();
        }
        let first = n.min(self.arr.len() - tail);
        fast_copy(&mut self.arr[tail..tail + first], &buf[..first]);
        if first < n {
            fast_copy(&mut self.arr[..n - first], &buf[first..n]);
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
