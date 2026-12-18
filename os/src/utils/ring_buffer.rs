//! a byte ring buffer
#![allow(missing_docs)]

use alloc::{vec, vec::Vec};
use core::cmp;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum RingBufferState {
    #[default]
    EMPTY,
    FULL,
    NORMAL,
}

pub struct RingBuffer {
    arr: Vec<u8>,
    // NOTE: When and only when `head` equals `tail`, `state` can only be `Full` or `Empty`.
    head: usize,
    tail: usize,
    state: RingBufferState,
}

impl RingBuffer {
    pub fn new(len: usize) -> Self {
        Self {
            arr: vec![0; len],
            head: 0,
            tail: 0,
            state: RingBufferState::EMPTY,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.state == RingBufferState::EMPTY
    }

    pub fn is_full(&self) -> bool {
        self.state == RingBufferState::FULL
    }

    #[inline]
    pub fn len(&self) -> usize {
        match self.state {
            RingBufferState::EMPTY => 0,
            RingBufferState::FULL => self.arr.len(),
            RingBufferState::NORMAL => {
                if self.head < self.tail {
                    self.tail - self.head
                } else {
                    self.arr.len() - self.head + self.tail
                }
            }
        }
    }

    /// Read as much as possible to fill `buf`.
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        if self.state == RingBufferState::EMPTY || buf.is_empty() {
            return 0;
        }

        let ret_len;
        let n = self.arr.len();
        if self.head < self.tail {
            ret_len = cmp::min(self.tail - self.head, buf.len());
            crate::utils::fast_copy(&mut buf[..ret_len], &self.arr[self.head..self.head + ret_len]);
        } else {
            // also handles full
            ret_len = cmp::min(n - self.head + self.tail, buf.len());
            if ret_len <= (n - self.head) {
                crate::utils::fast_copy(&mut buf[..ret_len], &self.arr[self.head..self.head + ret_len]);
            } else {
                let right_len = n - self.head;
                crate::utils::fast_copy(&mut buf[..right_len], &self.arr[self.head..]);
                crate::utils::fast_copy(&mut buf[right_len..ret_len], &self.arr[..(ret_len - right_len)]);
            }
        }
        let next_head = self.head + ret_len;
        self.head = if next_head >= n { next_head - n } else { next_head };

        if self.head == self.tail {
            self.state = RingBufferState::EMPTY;
        } else {
            self.state = RingBufferState::NORMAL;
        }

        ret_len
    }

    /// Write as much as possible to fill the ring buffer.
    pub fn write(&mut self, buf: &[u8]) -> usize {
        if self.state == RingBufferState::FULL || buf.is_empty() {
            return 0;
        }

        let ret_len;
        let n = self.arr.len();
        if self.head <= self.tail {
            // also handles empty
            ret_len = cmp::min(n - (self.tail - self.head), buf.len());
            if ret_len <= (n - self.tail) {
                crate::utils::fast_copy(&mut self.arr[self.tail..self.tail + ret_len], &buf[..ret_len]);
            } else {
                crate::utils::fast_copy(&mut self.arr[self.tail..], &buf[..n - self.tail]);
                crate::utils::fast_copy(
                    &mut self.arr[..(ret_len - (n - self.tail))],
                    &buf[n - self.tail..ret_len],
                );
            }
        } else {
            ret_len = cmp::min(self.head - self.tail, buf.len());
            crate::utils::fast_copy(&mut self.arr[self.tail..self.tail + ret_len], &buf[..ret_len]);
        }
        let next_tail = self.tail + ret_len;
        self.tail = if next_tail >= n { next_tail - n } else { next_tail };

        if self.head == self.tail {
            self.state = RingBufferState::FULL;
        } else {
            self.state = RingBufferState::NORMAL;
        }

        ret_len
    }

    pub fn dequeue(&mut self) -> Option<u8> {
        if self.is_empty() {
            return None;
        }

        let n = self.arr.len();
        let c = self.arr[self.head];
        self.head = (self.head + 1) % n;
        if self.head == self.tail {
            self.state = RingBufferState::EMPTY;
        } else {
            self.state = RingBufferState::NORMAL;
        }
        Some(c)
    }

    pub fn enqueue(&mut self, byte: u8) -> Option<()> {
        if self.is_full() {
            return None;
        }

        let n = self.arr.len();
        self.arr[self.tail] = byte;
        self.tail = (self.tail + 1) % n;
        if self.head == self.tail {
            self.state = RingBufferState::FULL;
        } else {
            self.state = RingBufferState::NORMAL;
        }
        Some(())
    }
}
