//! In-kernel IPv4 loopback TCP stream fast-path.
//!
//! Bypasses smoltcp packetization, IP/TCP headers, software checksums, and
//! interface polling for local `127.0.0.1` TCP connections while preserving
//! POSIX stream semantics (blocking/non-blocking I/O, half-close `shutdown`,
//! EOF, `EPIPE`, and `poll`/`select`/`epoll` readiness).

use alloc::{sync::Arc, vec::Vec};
use core::task::Waker;

use crate::{
    sync::mutex::SpinLock,
    syscall::SysError,
};

use super::{socket::PollState, RCV_SHUTDOWN, SEND_SHUTDOWN, SHUTDOWN_MASK};

pub(super) const LOOPBACK_TCP_BUF_LEN: usize = 512 * 1024;

/// Fixed flow-control limit, lazily initialized storage. Before the first
/// wrap, only [0, data.len()) has ever been written. A wrap is possible
/// only after the whole ring has been initialized. Draining resets the
/// cursor so repeated short exchanges keep reusing the same small buffer.
#[derive(Default)]
struct StreamQueue {
    data: Vec<u8>,
    head: usize,
    queued: usize,
}

impl StreamQueue {
    fn is_empty(&self) -> bool {
        self.queued == 0
    }

    fn is_full(&self) -> bool {
        self.queued == LOOPBACK_TCP_BUF_LEN
    }

    fn write(&mut self, src: &[u8]) -> Result<usize, SysError> {
        let limit = LOOPBACK_TCP_BUF_LEN;
        let count = src.len().min(limit - self.queued);
        let tail = (self.head + self.queued) % limit;
        let first = count.min(limit - tail);
        let end = tail + first;
        if end > self.data.len() {
            let used = self.data.len();
            // Reserve before changing the stream, including on allocation failure.
            let target = end.next_power_of_two();
            self.data.try_reserve_exact(target - used).map_err(|_| SysError::ENOMEM)?;
            let split = used - tail;
            self.data[tail..].copy_from_slice(&src[..split]);
            self.data.extend_from_slice(&src[split..first]);
        } else {
            self.data[tail..end].copy_from_slice(&src[..first]);
        }
        if first < count {
            self.data[..count - first].copy_from_slice(&src[first..count]);
        }
        self.queued += count;
        Ok(count)
    }

    fn read(&mut self, dst: &mut [u8]) -> usize {
        let count = dst.len().min(self.queued);
        let first = count.min(LOOPBACK_TCP_BUF_LEN - self.head);
        dst[..first].copy_from_slice(&self.data[self.head..self.head + first]);
        if first < count {
            dst[first..count].copy_from_slice(&self.data[..count - first]);
        }
        self.queued -= count;
        self.head = if self.is_empty() { 0 } else { (self.head + count) % LOOPBACK_TCP_BUF_LEN };
        count
    }
}

struct LoopbackPair {
    /// Client -> Server stream buffer
    c2s: StreamQueue,
    /// Server -> Client stream buffer
    s2c: StreamQueue,
    client_reset: bool,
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
            c2s: StreamQueue::default(),
            s2c: StreamQueue::default(),
            client_reset: false,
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

    #[inline]
    pub fn try_send(&self, data: &[u8], waker: Option<&Waker>) -> Result<usize, SysError> {
        let (res, wake_peer) = {
            let mut guard = self.pair.lock();
            let p = &mut *guard;
            if self.is_client && core::mem::take(&mut p.client_reset) {
                return Err(SysError::ECONNRESET);
            }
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
            } else if !tx.is_full() {
                let n = tx.write(data)?;
                (Ok(n), peer_r_waker.take())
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

    /// A listener closed without accepting this connection. Report reset
    /// once, then EOF. Dropping the queued endpoint wakes the client.
    pub(super) fn abort_pending(&self) {
        debug_assert!(!self.is_client);
        self.pair.lock().client_reset = true;
    }

    /// Snapshot the available prefix before validating a userspace receive
    /// range. The actual dequeue rechecks the queue under the same lock.
    pub(super) fn available(&self, waker: &Waker) -> Result<Option<usize>, SysError> {
        let mut p = self.pair.lock();
        let p = &mut *p;
        if self.is_client && core::mem::take(&mut p.client_reset) {
            return Err(SysError::ECONNRESET);
        }
        let (rx, closed, reader) = if self.is_client {
            (&p.s2c, p.s_wr_closed, &mut p.c_read_waker)
        } else {
            (&p.c2s, p.c_wr_closed, &mut p.s_read_waker)
        };
        if closed || !rx.is_empty() {
            Ok(Some(rx.queued))
        } else {
            *reader = Some(waker.clone());
            Ok(None)
        }
    }

    #[inline]
    pub fn try_recv(&self, data: &mut [u8], waker: Option<&Waker>) -> Result<usize, SysError> {
        let (res, wake_peer) = {
            let mut guard = self.pair.lock();
            let p = &mut *guard;
            if self.is_client && core::mem::take(&mut p.client_reset) {
                return Err(SysError::ECONNRESET);
            }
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

    pub fn poll_state(&self, waker: &Waker, shutdown: u8) -> PollState {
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

        let readable = !rx.is_empty() || peer_wr_closed || shutdown & RCV_SHUTDOWN != 0;
        let writable = !tx.is_full() || peer_rd_closed || shutdown & SEND_SHUTDOWN != 0;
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
        let waiters = {
            let mut p = self.pair.lock();
            let read = mask & RCV_SHUTDOWN != 0;
            let write = mask & SEND_SHUTDOWN != 0;
            if self.is_client {
                p.c_rd_closed |= read;
                p.c_wr_closed |= write;
            } else {
                p.s_rd_closed |= read;
                p.s_wr_closed |= write;
            }
            // A local shutdown can also release a blocked operation on a
            // duplicate descriptor. Wake both ends of each affected direction.
            let c2s = if self.is_client { write } else { read };
            let s2c = if self.is_client { read } else { write };
            [
                if c2s { p.c_write_waker.take() } else { None },
                if c2s { p.s_read_waker.take() } else { None },
                if s2c { p.s_write_waker.take() } else { None },
                if s2c { p.c_read_waker.take() } else { None },
            ]
        };
        for waker in waiters.into_iter().flatten() {
            waker.wake();
        }
    }
}

impl Drop for LoopbackEnd {
    fn drop(&mut self) {
        self.shutdown(SHUTDOWN_MASK);
    }
}
