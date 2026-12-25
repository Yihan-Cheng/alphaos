//! Bounded, ordered transport for pipes and loopback streams. TCP and
//! pipes share one retention cap. No sender memory is exposed without COW.
use super::RingBuffer;
use crate::config::PAGE_SIZE;
#[cfg(not(feature = "smp"))]
use {
    crate::mm::{FrameTracker, UserVmSpace},
    alloc::collections::VecDeque,
    core::sync::atomic::{AtomicUsize, Ordering},
    hal::{addr::RangePPNHal, util::smart_point::StrongArc},
};

// Pages always precede bytes. While the ordinary ring has any data,
// writes go to its tail. A short read can consume part of a page.
pub(crate) struct PageStream {
    limit: usize,
    bytes: RingBuffer,
    #[cfg(not(feature = "smp"))]
    pages: VecDeque<StrongArc<FrameTracker>>,
    offset: usize,
}

#[cfg(not(feature = "smp"))]
static QUEUED_PAGES: AtomicUsize = AtomicUsize::new(0);

impl PageStream {
    #[inline]
    pub(crate) fn new(limit: usize, initial: usize) -> Self {
        Self {
            limit,
            bytes: RingBuffer::stream(limit, initial),
            #[cfg(not(feature = "smp"))]
            pages: VecDeque::new(),
            offset: 0,
        }
    }

    fn pending_bytes(&self) -> usize {
        #[cfg(not(feature = "smp"))]
        {
            self.pages.len() * PAGE_SIZE - self.offset
        }
        #[cfg(feature = "smp")]
        {
            0
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.pending_bytes() + self.bytes.len()
    }
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub(crate) fn is_full(&self) -> bool {
        self.len() == self.limit || self.bytes.is_full()
    }

    #[inline]
    pub(crate) fn ensure_room(&mut self, len: usize) -> bool {
        len <= self.limit - self.len() && self.bytes.ensure_room(len)
    }

    #[inline]
    pub(crate) fn write(&mut self, data: &[u8]) -> usize {
        let available = self.limit - self.len();
        self.bytes.write(&data[..data.len().min(available)])
    }

    #[inline]
    pub(crate) fn read(&mut self, data: &mut [u8]) -> usize {
        #[cfg(not(feature = "smp"))]
        if !self.pages.is_empty() {
            return self.read_pages(data);
        }
        self.bytes.read(data)
    }

    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn read_pages(&mut self, data: &mut [u8]) -> usize {
        let mut n = 0;
        while let Some(frame) = self.pages.front() {
            let part = (data.len() - n).min(PAGE_SIZE - self.offset);
            let src = frame.range_ppn.get_slice::<u8>();
            crate::utils::fast_copy(
                &mut data[n..n + part],
                &src[self.offset..self.offset + part],
            );
            n += part;
            self.offset += part;
            if self.offset == PAGE_SIZE {
                self.offset = 0;
                self.pages.pop_front();
                QUEUED_PAGES.fetch_sub(1, Ordering::Relaxed);
            }
            if n == data.len() {
                break;
            }
        }
        n
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn transfer(
        &mut self,
        vm: &mut UserVmSpace,
        addr: usize,
        len: usize,
        send: bool,
    ) -> Option<usize> {
        let available = if send {
            if !self.bytes.is_empty() {
                return None;
            }
            self.limit - self.len()
        } else {
            if self.offset != 0 {
                return None;
            }
            self.pending_bytes()
        };
        let count = len.min(available).min(128 * 1024) / PAGE_SIZE;
        if count < 4 {
            return None;
        }
        if send {
            // At most 32 MiB retained globally. Reserve before touching PTEs.
            if QUEUED_PAGES.load(Ordering::Relaxed) + count > 8192
                || crate::mm::allocator::frame_counts().1 < 16384
            {
                return None;
            }
            self.pages.try_reserve(count).ok()?;
        }
        vm.stream_pages(addr, count, send, &mut self.pages)?;
        if send {
            QUEUED_PAGES.fetch_add(count, Ordering::Relaxed);
        } else {
            self.pages.drain(..count);
            QUEUED_PAGES.fetch_sub(count, Ordering::Relaxed);
        }
        Some(count * PAGE_SIZE)
    }
}

#[cfg(not(feature = "smp"))]
impl Drop for PageStream {
    fn drop(&mut self) {
        QUEUED_PAGES.fetch_sub(self.pages.len(), Ordering::Relaxed);
    }
}
