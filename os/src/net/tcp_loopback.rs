// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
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
const LOOPBACK_TCP_INIT_LEN: usize = 128;

use crate::utils::page_stream::PageStream;
#[cfg(not(feature = "smp"))]
use crate::{mm::UserVmSpace, utils::page_stream::{LastRun,PageRun}};

// Ordered FIFO: optional repeated full-page prefix, then ordinary stream.
// Once a different write arrives no more repetitions can precede it.
struct Stream {
    rest: PageStream,
    #[cfg(not(feature = "smp"))]
    run: Option<Arc<PageRun>>,
    #[cfg(not(feature = "smp"))]
    last: LastRun,
    prefix: usize,
    offset: usize,
}

impl Stream {
    fn new(initial: usize) -> Self {
        Self {
            rest: PageStream::new(LOOPBACK_TCP_BUF_LEN, initial),
            #[cfg(not(feature = "smp"))]
            run: None,
            #[cfg(not(feature = "smp"))]
            last: LastRun::default(),
            prefix: 0,
            offset: 0,
        }
    }

    #[inline]
    fn len(&self) -> usize { self.prefix + self.rest.len() }
    #[inline]
    fn is_empty(&self) -> bool { self.prefix == 0 && self.rest.is_empty() }
    #[inline]
    fn is_full(&self) -> bool { self.len() == LOOPBACK_TCP_BUF_LEN || self.rest.is_full() }

    #[inline]
    fn write(&mut self, data: &[u8]) -> usize {
        #[cfg(not(feature = "smp"))]
        self.last.clear();
        if self.prefix == 0 { return self.rest.write(data); }
        self.rest.write(&data[..data.len().min(LOOPBACK_TCP_BUF_LEN - self.len())])
    }

    #[inline]
    fn read(&mut self, data: &mut [u8]) -> usize {
        #[cfg(not(feature = "smp"))]
        if self.prefix != 0 { return self.read_prefix(data); }
        self.rest.read(data)
    }

    // A read may stop anywhere in an earlier send. Never round it up
    // to a page or let a later byte overtake the snapshot.
    #[cfg(not(feature = "smp"))]
    fn read_prefix(&mut self, data: &mut [u8]) -> usize {
        let run = self.run.as_ref().unwrap();
        let n = data.len().min(self.prefix);
        let mut left = &mut data[..n];
        while !left.is_empty() {
            let part = left.len().min(run.len() - self.offset);
            run.copy_to(self.offset, &mut left[..part]);
            self.offset += part;
            if self.offset == run.len() { self.offset = 0; }
            left = &mut left[part..];
        }
        self.prefix -= n;
        if self.prefix == 0 { self.run = None; }
        n
    }

    #[cfg(not(feature = "smp"))]
    fn transfer(&mut self, vm: &mut UserVmSpace, addr: usize, len: usize, send: bool) -> Option<usize> {
        if send {
            let n = len.min(LOOPBACK_TCP_BUF_LEN - self.len()).min(128 * 1024);
            if self.rest.is_empty() && n >= 4 * crate::config::PAGE_SIZE {
                if let Some(run) = &self.run {
                    if run.matches(vm, addr, n) {
                        self.prefix += n;
                        return Some(n);
                    }
                } else {
                    let run = self.last.take().filter(|block| block.matches(vm, addr, n))
                        .or_else(|| Arc::try_new(PageRun::capture(vm, addr, n)?).ok());
                    if let Some(block) = run {
                        self.run = Some(block);
                        self.prefix = n;
                        return Some(n);
                    }
                }
            }
            return self.rest.transfer(vm, addr, n, true);
        }
        if let Some(run) = &self.run {
            if self.offset != 0 || len < run.len() { return None; }
            run.receive(vm, addr)?;
            let n = run.len();
            self.prefix -= n;
            if self.prefix == 0 {
                let block = self.run.take().unwrap();
                if self.rest.is_empty() { self.last.retain(block); }
            }
            return Some(n);
        }
        self.rest.transfer(vm, addr, len, false)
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
            c2s: Stream::new(LOOPBACK_TCP_INIT_LEN),
            s2c: Stream::new(LOOPBACK_TCP_INIT_LEN),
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
        // A peer may have closed its writer while queued data still
        // remained. Draining that data must not re-arm an idle pin.
        let eof_after_drain = !send && if self.is_client { p.s_wr_closed } else { p.c_wr_closed };
        let (stream, closed, peer) = match (self.is_client, send) {
            (true, true) => (&mut p.c2s, p.c_wr_closed || p.s_rd_closed, &mut p.s_read_waker),
            (false, true) => (&mut p.s2c, p.s_wr_closed || p.c_rd_closed, &mut p.c_read_waker),
            (true, false) => (&mut p.s2c, p.c_rd_closed, &mut p.s_write_waker),
            (false, false) => (&mut p.c2s, p.s_rd_closed, &mut p.c_write_waker),
        };
        if closed { return None; }
        let n = stream.transfer(vm, addr, len, send)?;
        if eof_after_drain { stream.last.clear(); }
        let wake = peer.take();
        drop(guard);
        if let Some(w) = wake { w.wake(); }
        Some(n)
    }

    // A waiting peer needs the full path, which owns wakeups, signal
    // delivery and scheduling. A resident hit cannot wake anyone.
    #[cfg(not(feature = "smp"))]
    pub(super) unsafe fn resident_bytes(&self, ptr: usize, len: usize, send: bool) -> Option<usize> {
        let mut guard = self.pair.lock();
        let p = &mut *guard;
        let (stream, closed, peer) = match (self.is_client, send) {
            (true, true) => (&mut p.c2s, p.c_wr_closed || p.s_rd_closed, &p.s_read_waker),
            (false, true) => (&mut p.s2c, p.s_wr_closed || p.c_rd_closed, &p.c_read_waker),
            (true, false) => (&mut p.s2c, p.c_rd_closed, &p.s_write_waker),
            (false, false) => (&mut p.c2s, p.s_rd_closed, &p.c_write_waker),
        };
        if closed || !matches!(peer, SocketWaiters::Empty)
            || stream.prefix != 0 || !stream.last.is_empty() { return None; }
        unsafe { stream.rest.resident_bytes(ptr, len, send) }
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

    pub fn poll_state(&self, waker: Option<&Waker>, read: bool, write: bool) -> PollState {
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
        if let Some(waker) = waker {
            if read && !readable { self_r_waker.register(waker); }
            if write && !writable { self_w_waker.register(waker); }
            // A close-only poll is independent of ordinary data and space. A
            // full shutdown on either endpoint is visible to both sides.
            if !read && !write && !hangup { p.hangup.register(waker); }
        }
        PollState { readable, writable, hangup }
    }

    pub fn shutdown(&self, mask: u8) {
        // A dup or fork can shut down this very endpoint while another
        // task is sleeping on it. Wake both ends of each closed direction,
        // leaving the opposite direction's registrations intact.
        let mut wake = [None, None, None, None, None];
        let mut discarded = None;
        #[cfg(not(feature = "smp"))]
        let mut idle = None;
        {
            let mut p = self.pair.lock();
            if mask & RCV_SHUTDOWN != 0 {
                // The closed direction now returns EOF/EPIPE on both ends.
                // Detach its queue atomically, even after a partial read.
                // Zero initial storage keeps this path allocation-free.
                if self.is_client {
                    if !p.c_rd_closed {
                        p.c_rd_closed = true;
                        discarded = Some(core::mem::replace(&mut p.s2c, Stream::new(0)));
                    }
                    wake[0] = p.c_read_waker.take();
                    wake[1] = p.s_write_waker.take();
                } else {
                    if !p.s_rd_closed {
                        p.s_rd_closed = true;
                        discarded = Some(core::mem::replace(&mut p.c2s, Stream::new(0)));
                    }
                    wake[0] = p.s_read_waker.take();
                    wake[1] = p.c_write_waker.take();
                }
            }
            if mask & SEND_SHUTDOWN != 0 {
                // SHUT_WR preserves every queued byte until the peer
                // drains it. Only an idle sender snapshot is redundant.
                #[cfg(not(feature = "smp"))]
                {
                    let tx = if self.is_client { &mut p.c2s } else { &mut p.s2c };
                    idle = Some(core::mem::take(&mut tx.last));
                }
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
        // Frame and page-budget release must run outside the pair lock.
        drop(discarded);
        #[cfg(not(feature = "smp"))]
        drop(idle);
        for w in wake.into_iter().flatten() { w.wake(); }
    }
}

impl Drop for LoopbackEnd {
    fn drop(&mut self) {
        self.shutdown(SHUTDOWN_MASK);
    }
}
