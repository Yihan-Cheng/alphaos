//! In-kernel IPv4 loopback TCP stream fast-path.
//!
//! Bypasses smoltcp packetization, IP/TCP headers, software checksums, and
//! interface polling for local `127.0.0.1` TCP connections while preserving
//! POSIX stream semantics (blocking/non-blocking I/O, half-close `shutdown`,
//! EOF, `EPIPE`, and `poll`/`select`/`epoll` readiness).

use alloc::sync::Arc;
use core::task::Waker;

use crate::{
    sync::mutex::SpinLock,
    syscall::SysError,
    utils::RingBuffer,
};

use super::{socket::PollState, RCV_SHUTDOWN, SEND_SHUTDOWN, SHUTDOWN_MASK};

pub(super) const LOOPBACK_TCP_BUF_LEN: usize = 1024 * 1024;
const LOOPBACK_TCP_INIT_LEN: usize = 16 * 1024;

use crate::config::PAGE_SIZE;
#[cfg(not(feature = "smp"))]
use {crate::mm::{FrameTracker, UserVmSpace}, alloc::collections::VecDeque,
    hal::{addr::RangePPNHal, util::smart_point::StrongArc},
    core::sync::atomic::{AtomicUsize, Ordering}};

// Pages always precede bytes. While the ordinary ring has any data,
// writes go to its tail. A short read can consume part of a page.
struct Stream {
    bytes: RingBuffer,
    #[cfg(not(feature = "smp"))]
    pages: VecDeque<StrongArc<FrameTracker>>,
    offset: usize,
}

#[cfg(not(feature = "smp"))]
static QUEUED_PAGES: AtomicUsize = AtomicUsize::new(0);

impl Stream {
    fn new() -> Self {
        Self {
            bytes: RingBuffer::stream(LOOPBACK_TCP_BUF_LEN, LOOPBACK_TCP_INIT_LEN),
            #[cfg(not(feature = "smp"))]
            pages: VecDeque::new(),
            offset: 0,
        }
    }

    fn pending_bytes(&self) -> usize {
        #[cfg(not(feature = "smp"))]
        { self.pages.len() * PAGE_SIZE - self.offset }
        #[cfg(feature = "smp")]
        { 0 }
    }

    fn len(&self) -> usize { self.pending_bytes() + self.bytes.len() }
    fn is_empty(&self) -> bool { self.len() == 0 }
    fn is_full(&self) -> bool { self.len() == LOOPBACK_TCP_BUF_LEN || self.bytes.is_full() }

    fn write(&mut self, data: &[u8]) -> usize {
        let available = LOOPBACK_TCP_BUF_LEN - self.len();
        self.bytes.write(&data[..data.len().min(available)])
    }

    fn read(&mut self, data: &mut [u8]) -> usize {
        #[cfg(not(feature = "smp"))]
        if !self.pages.is_empty() {
            let mut n = 0;
            while let Some(frame) = self.pages.front() {
                let part = (data.len() - n).min(PAGE_SIZE - self.offset);
                let src = frame.range_ppn.get_slice::<u8>();
                crate::utils::fast_copy(&mut data[n..n + part], &src[self.offset..self.offset + part]);
                n += part;
                self.offset += part;
                if self.offset == PAGE_SIZE {
                    self.offset = 0;
                    self.pages.pop_front();
                    QUEUED_PAGES.fetch_sub(1, Ordering::Relaxed);
                }
                if n == data.len() { break; }
            }
            return n;
        }
        self.bytes.read(data)
    }

    #[cfg(not(feature = "smp"))]
    fn transfer(&mut self, vm: &mut UserVmSpace, addr: usize, len: usize, send: bool) -> Option<usize> {
        let available = if send {
            if !self.bytes.is_empty() { return None; }
            LOOPBACK_TCP_BUF_LEN - self.len()
        } else {
            if self.offset != 0 { return None; }
            self.pending_bytes()
        };
        let count = len.min(available).min(128 * 1024) / PAGE_SIZE;
        if count < 4 { return None; }
        if send {
            // At most 32 MiB retained globally. Reserve before touching PTEs.
            if QUEUED_PAGES.load(Ordering::Relaxed) + count > 8192 ||
                crate::mm::allocator::frame_counts().1 < 16384 { return None; }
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
impl Drop for Stream {
    fn drop(&mut self) {
        QUEUED_PAGES.fetch_sub(self.pages.len(), Ordering::Relaxed);
    }
}

struct LoopbackPair {
    /// Client -> Server stream buffer
    c2s: Stream,
    /// Server -> Client stream buffer
    s2c: Stream,
    c_wr_closed: bool,
    s_wr_closed: bool,
    c_rd_closed: bool,
    s_rd_closed: bool,
    c_read_waker: Option<Waker>,
    c_write_waker: Option<Waker>,
    s_read_waker: Option<Waker>,
    s_write_waker: Option<Waker>,
}

pub struct LoopbackEnd {
    pair: Arc<SpinLock<LoopbackPair>>,
    is_client: bool,
}

impl LoopbackEnd {
    pub fn new_pair() -> (Self, Self) {
        let pair = Arc::new(SpinLock::new(LoopbackPair {
            c2s: Stream::new(),
            s2c: Stream::new(),
            c_wr_closed: false,
            s_wr_closed: false,
            c_rd_closed: false,
            s_rd_closed: false,
            c_read_waker: None,
            c_write_waker: None,
            s_read_waker: None,
            s_write_waker: None,
        }));
        (
            Self { pair: pair.clone(), is_client: true },
            Self { pair, is_client: false },
        )
    }

    #[cfg(not(feature = "smp"))]
    pub(super) fn transfer_pages(&self, vm: &mut UserVmSpace, addr: usize, len: usize, send: bool) -> Option<usize> {
        let mut guard = self.pair.lock();
        let p = &mut *guard;
        let (stream, closed, peer) = match (self.is_client, send) {
            (true, true) => (&mut p.c2s, p.c_wr_closed || p.s_rd_closed, &mut p.s_read_waker),
            (false, true) => (&mut p.s2c, p.s_wr_closed || p.c_rd_closed, &mut p.c_read_waker),
            (true, false) => (&mut p.s2c, p.c_rd_closed, &mut p.s_write_waker),
            (false, false) => (&mut p.c2s, p.s_rd_closed, &mut p.c_write_waker),
        };
        if closed { return None; }
        let n = stream.transfer(vm, addr, len, send)?;
        let wake = peer.take();
        drop(guard);
        if let Some(w) = wake { w.wake(); }
        Some(n)
    }

    #[inline]
    pub fn try_send(&self, data: &[u8], waker: Option<&Waker>) -> Result<usize, SysError> {
        let (res, wake_peer) = {
            let mut guard = self.pair.lock();
            let p = &mut *guard;
            let (tx, self_wr_closed, peer_rd_closed, self_w_waker, peer_r_waker) = if self.is_client {
                (
                    &mut p.c2s,
                    p.c_wr_closed,
                    p.s_rd_closed,
                    &mut p.c_write_waker,
                    &mut p.s_read_waker,
                )
            } else {
                (
                    &mut p.s2c,
                    p.s_wr_closed,
                    p.c_rd_closed,
                    &mut p.s_write_waker,
                    &mut p.c_read_waker,
                )
            };

            if self_wr_closed || peer_rd_closed {
                (Err(SysError::EPIPE), None)
            } else if data.is_empty() {
                (Ok(0), None)
            } else if let Some(n) = core::num::NonZeroUsize::new(tx.write(data)) {
                (Ok(n.get()), peer_r_waker.take())
            } else {
                if let Some(w) = waker {
                    *self_w_waker = Some(w.clone());
                }
                (Err(SysError::EAGAIN), None)
            }
        };
        if let Some(w) = wake_peer {
            w.wake();
        }
        res
    }

    #[inline]
    pub fn try_recv(&self, data: &mut [u8], waker: Option<&Waker>) -> Result<usize, SysError> {
        let (res, wake_peer) = {
            let mut guard = self.pair.lock();
            let p = &mut *guard;
            let (rx, peer_wr_closed, self_r_waker, peer_w_waker) = if self.is_client {
                (
                    &mut p.s2c,
                    p.s_wr_closed,
                    &mut p.c_read_waker,
                    &mut p.s_write_waker,
                )
            } else {
                (
                    &mut p.c2s,
                    p.c_wr_closed,
                    &mut p.s_read_waker,
                    &mut p.c_write_waker,
                )
            };

            if !rx.is_empty() {
                let n = rx.read(data);
                (Ok(n), peer_w_waker.take())
            } else if peer_wr_closed || data.is_empty() {
                (Ok(0), None)
            } else {
                if let Some(w) = waker {
                    *self_r_waker = Some(w.clone());
                }
                (Err(SysError::EAGAIN), None)
            }
        };
        if let Some(w) = wake_peer {
            w.wake();
        }
        res
    }

    /// Check whether data is ready (`Ok(avail > 0)`), EOF (`Ok(0)`), or would block (`Err(EAGAIN)`).
    #[inline]
    pub fn check_readable(&self, waker: Option<&Waker>) -> Result<usize, SysError> {
        let mut guard = self.pair.lock();
        let p = &mut *guard;
        let (rx, peer_wr_closed, self_r_waker) = if self.is_client {
            (&p.s2c, p.s_wr_closed, &mut p.c_read_waker)
        } else {
            (&p.c2s, p.c_wr_closed, &mut p.s_read_waker)
        };
        let avail = rx.len();
        if avail != 0 {
            Ok(avail)
        } else if peer_wr_closed {
            Ok(0)
        } else {
            if let Some(w) = waker {
                *self_r_waker = Some(w.clone());
            }
            Err(SysError::EAGAIN)
        }
    }

    pub fn poll_state(&self, waker: &Waker) -> PollState {
        let mut guard = self.pair.lock();
        let p = &mut *guard;
        let (rx, tx, peer_wr_closed, peer_rd_closed, self_r_waker, self_w_waker) = if self.is_client {
            (
                &p.s2c,
                &p.c2s,
                p.s_wr_closed,
                p.s_rd_closed,
                &mut p.c_read_waker,
                &mut p.c_write_waker,
            )
        } else {
            (
                &p.c2s,
                &p.s2c,
                p.c_wr_closed,
                p.c_rd_closed,
                &mut p.s_read_waker,
                &mut p.s_write_waker,
            )
        };

        let readable = !rx.is_empty() || peer_wr_closed;
        let writable = !tx.is_full() || peer_rd_closed;
        let hangup = peer_wr_closed && peer_rd_closed;
        if !readable {
            *self_r_waker = Some(waker.clone());
        }
        if !writable {
            *self_w_waker = Some(waker.clone());
        }
        PollState { readable, writable, hangup }
    }

    pub fn shutdown(&self, mask: u8) {
        let (wake_r, wake_w) = {
            let mut p = self.pair.lock();
            if self.is_client {
                if mask & RCV_SHUTDOWN != 0 {
                    p.c_rd_closed = true;
                }
                if mask & SEND_SHUTDOWN != 0 {
                    p.c_wr_closed = true;
                }
                (p.s_read_waker.take(), p.s_write_waker.take())
            } else {
                if mask & RCV_SHUTDOWN != 0 {
                    p.s_rd_closed = true;
                }
                if mask & SEND_SHUTDOWN != 0 {
                    p.s_wr_closed = true;
                }
                (p.c_read_waker.take(), p.c_write_waker.take())
            }
        };
        if let Some(w) = wake_r {
            w.wake();
        }
        if let Some(w) = wake_w {
            w.wake();
        }
    }
}

impl Drop for LoopbackEnd {
    fn drop(&mut self) {
        self.shutdown(SHUTDOWN_MASK);
    }
}
