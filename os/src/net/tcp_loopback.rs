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
};

use super::{socket::{PollState, SocketWaiters}, RCV_SHUTDOWN, SEND_SHUTDOWN, SHUTDOWN_MASK};

pub(super) const LOOPBACK_TCP_BUF_LEN: usize = 1024 * 1024;
// Short request/response pairs need only a small initial allocation.
// Stream growth is geometric and keeps the same 1 MiB limit per direction.
const LOOPBACK_TCP_INIT_LEN: usize = 512;

use crate::utils::page_stream::PageStream as Stream;
#[cfg(not(feature = "smp"))]
use crate::mm::UserVmSpace;

struct LoopbackPair {
    /// Client -> Server stream buffer
    c2s: Stream,
    /// Server -> Client stream buffer
    s2c: Stream,
    c_wr_closed: bool,
    s_wr_closed: bool,
    c_rd_closed: bool,
    s_rd_closed: bool,
    c_read_waker: SocketWaiters,
    c_write_waker: SocketWaiters,
    s_read_waker: SocketWaiters,
    s_write_waker: SocketWaiters,
    hangup: SocketWaiters,
}

pub struct LoopbackEnd {
    pair: Arc<SpinLock<LoopbackPair>>,
    is_client: bool,
}

impl LoopbackEnd {
    pub fn new_pair() -> (Self, Self) {
        let pair = Arc::new(SpinLock::new(LoopbackPair {
            c2s: Stream::new(LOOPBACK_TCP_BUF_LEN, LOOPBACK_TCP_INIT_LEN),
            s2c: Stream::new(LOOPBACK_TCP_BUF_LEN, LOOPBACK_TCP_INIT_LEN),
            c_wr_closed: false,
            s_wr_closed: false,
            c_rd_closed: false,
            s_rd_closed: false,
            c_read_waker: SocketWaiters::Empty,
            c_write_waker: SocketWaiters::Empty,
            s_read_waker: SocketWaiters::Empty,
            s_write_waker: SocketWaiters::Empty,
            hangup: SocketWaiters::Empty,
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
    pub fn try_send(&self, data: &[u8], waker: Option<&Waker>, blocking: bool) -> Result<usize, SysError> {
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
            } else if blocking && data.len() <= crate::config::PAGE_SIZE
                && data.len() > LOOPBACK_TCP_BUF_LEN - tx.len()
            {
                // A small blocking write can wait for the reader to free
                // enough space. No prefix is visible on Pending or EINTR.
                // Larger and nonblocking writes still make partial progress.
                if let Some(w) = waker { self_w_waker.register(w); }
                (Err(SysError::EAGAIN), None)
            } else if let Some(n) = core::num::NonZeroUsize::new(tx.write(data)) {
                (Ok(n.get()), peer_r_waker.take())
            } else {
                if let Some(w) = waker {
                    self_w_waker.register(w);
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
            let local_closed = if self.is_client { p.c_rd_closed } else { p.s_rd_closed };
            if local_closed { return Ok(0); }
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
                    self_r_waker.register(w);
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
        let local_closed = if self.is_client { p.c_rd_closed } else { p.s_rd_closed };
        if local_closed { return Ok(0); }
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
                self_r_waker.register(w);
            }
            Err(SysError::EAGAIN)
        }
    }

    pub fn poll_state(&self, waker: &Waker, read: bool, write: bool) -> PollState {
        let mut guard = self.pair.lock();
        let p = &mut *guard;
        let (local_rd, local_wr) = if self.is_client {
            (p.c_rd_closed, p.c_wr_closed)
        } else {
            (p.s_rd_closed, p.s_wr_closed)
        };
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

        let readable = read && (local_rd || !rx.is_empty() || peer_wr_closed);
        let writable = write && (local_wr || !tx.is_full() || peer_rd_closed);
        let hangup = (peer_wr_closed && peer_rd_closed) || (local_rd && local_wr);
        if read && !readable { self_r_waker.register(waker); }
        if write && !writable { self_w_waker.register(waker); }
        // A close-only poll is independent of ordinary data and space. A
        // full shutdown on either endpoint is visible to both sides.
        if !read && !write && !hangup { p.hangup.register(waker); }
        PollState { readable, writable, hangup }
    }

    pub fn shutdown(&self, mask: u8) {
        // A dup or fork can shut down this very endpoint while another
        // task is sleeping on it. Wake both ends of each closed direction,
        // leaving the opposite direction's registrations intact.
        let mut wake = [None, None, None, None, None];
        {
            let mut p = self.pair.lock();
            if mask & RCV_SHUTDOWN != 0 {
                if self.is_client {
                    p.c_rd_closed = true;
                    wake[0] = p.c_read_waker.take();
                    wake[1] = p.s_write_waker.take();
                } else {
                    p.s_rd_closed = true;
                    wake[0] = p.s_read_waker.take();
                    wake[1] = p.c_write_waker.take();
                }
            }
            if mask & SEND_SHUTDOWN != 0 {
                if self.is_client {
                    p.c_wr_closed = true;
                    wake[2] = p.c_write_waker.take();
                    wake[3] = p.s_read_waker.take();
                } else {
                    p.s_wr_closed = true;
                    wake[2] = p.s_write_waker.take();
                    wake[3] = p.c_read_waker.take();
                }
            }
            if (p.c_rd_closed && p.c_wr_closed) || (p.s_rd_closed && p.s_wr_closed) {
                wake[4] = p.hangup.take();
            }
        }
        for w in wake.into_iter().flatten() { w.wake(); }
    }
}

impl Drop for LoopbackEnd {
    fn drop(&mut self) {
        self.shutdown(SHUTDOWN_MASK);
    }
}
