//! Ordered payload delivery between two accepted sockets on the local IP device.
//! smoltcp retains both handles, including handshake, options, FIN and reset.

use alloc::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::{
    sync::atomic::{AtomicUsize, Ordering},
    task::Waker,
};
use smoltcp::{
    iface::SocketHandle,
    socket::{tcp::State, Socket},
    wire::IpEndpoint,
};

use super::{addr::LOCAL_IPV4, raw, socket::SockResult, SOCKET_SET, TCP_RX_BUF_LEN};
use crate::{sync::mutex::SpinNoIrqLock, syscall::SysError};

const WINDOW: usize = 2 * TCP_RX_BUF_LEN;
const MAX_PAIRS: usize = 32;
static PAIRS: AtomicUsize = AtomicUsize::new(0);
static CONNECTORS: SpinNoIrqLock<BTreeMap<SocketHandle, Weak<Pair>>> =
    SpinNoIrqLock::new(BTreeMap::new());

#[derive(Default, PartialEq, Eq)]
enum Route {
    #[default]
    Pending,
    Direct,
    Stack,
}

#[derive(Default)]
struct Lane {
    // Grow only as far as the high-water mark. Once the end is reached,
    // subsequent writes can wrap into the space freed by the reader.
    bytes: Vec<u8>,
    head: usize,
    used: usize,
    route: Route,
    readers: Vec<Waker>,
    writers: Vec<Waker>,
}

fn watch(waiters: &mut Vec<Waker>, waker: &Waker) {
    if !waiters.iter().any(|w| w.will_wake(waker)) {
        waiters.push(waker.clone());
    }
}

fn wake(waiters: Vec<Waker>) {
    for waker in waiters {
        waker.wake();
    }
}

impl Lane {
    // Do not let Vec's geometric growth exceed WINDOW for odd packet sizes.
    fn reserve(&mut self, end: usize) -> Option<()> {
        if end > self.bytes.capacity() {
            self.bytes
                .try_reserve_exact(end.next_power_of_two() - self.bytes.len())
                .ok()?;
        }
        Some(())
    }

    fn put(&mut self, src: &[u8]) -> Option<usize> {
        let n = src.len().min(WINDOW - self.used);
        let tail = (self.head + self.used) % WINDOW;
        let first = n.min(WINDOW - tail);
        self.reserve(tail + first)?;
        let initialized = first.min(self.bytes.len() - tail);
        self.bytes[tail..tail + initialized].copy_from_slice(&src[..initialized]);
        self.bytes.extend_from_slice(&src[initialized..first]);
        self.bytes[..n - first].copy_from_slice(&src[first..n]);
        self.used += n;
        Some(n)
    }

    fn take(&mut self, dst: &mut [u8]) -> usize {
        let n = dst.len().min(self.used);
        let first = n.min(WINDOW - self.head);
        dst[..first].copy_from_slice(&self.bytes[self.head..self.head + first]);
        dst[first..n].copy_from_slice(&self.bytes[..n - first]);
        self.used -= n;
        self.head = if self.used == 0 {
            0
        } else {
            (self.head + n) % WINDOW
        };
        n
    }
}

struct Pair([SpinNoIrqLock<Lane>; 2]);

impl Drop for Pair {
    fn drop(&mut self) {
        PAIRS.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) struct Endpoint {
    pair: Arc<Pair>,
    side: usize,
}

impl Endpoint {
    pub fn connector(handle: SocketHandle, local: IpEndpoint, peer: IpEndpoint) -> Option<Self> {
        if cfg!(feature = "smp")
            || local.addr != LOCAL_IPV4
            || peer.addr != LOCAL_IPV4
            || raw::observes_tcp()
        {
            return None;
        }
        PAIRS
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < MAX_PAIRS).then_some(n + 1)
            })
            .ok()?;
        let pair = Arc::new(Pair(core::array::from_fn(|_| {
            SpinNoIrqLock::new(Lane::default())
        })));
        CONNECTORS.lock().insert(handle, Arc::downgrade(&pair));
        Some(Self { pair, side: 0 })
    }

    pub fn accept(handle: SocketHandle, local: IpEndpoint, peer: IpEndpoint) -> Option<Self> {
        if cfg!(feature = "smp")
            || local.addr != LOCAL_IPV4
            || peer.addr != LOCAL_IPV4
            || raw::observes_tcp()
        {
            return None;
        }
        // Match a unique live reverse tuple, never just a reused port. No
        // suspension between checking the queues and publishing both lanes.
        let mut sockets = SOCKET_SET.0.lock();
        let client = {
            let mut matches = sockets.iter().filter_map(|(h, socket)| match socket {
                Socket::Tcp(tcp)
                    if h != handle
                        && tcp.state() == State::Established
                        && tcp.local_endpoint() == Some(peer)
                        && tcp.remote_endpoint() == Some(local) =>
                {
                    Some((h, tcp))
                }
                _ => None,
            });
            let (h, tcp) = matches.next()?;
            if matches.next().is_some() || tcp.send_queue() != 0 || tcp.recv_queue() != 0 {
                return None;
            }
            h
        };
        let server = sockets.get_mut::<smoltcp::socket::tcp::Socket>(handle);
        if server.state() != State::Established || server.send_queue() != 0 {
            return None;
        }
        let pair = CONNECTORS.lock().remove(&client)?.upgrade()?;
        // A client may have sent a greeting before accept. Preserve that
        // prefix before a subsequent write can enter the new lane.
        {
            let mut rx = pair.0[0].lock();
            let n = server.recv_queue();
            if n > WINDOW || rx.route != Route::Pending || pair.0[1].lock().route != Route::Pending
            {
                return None;
            }
            if n != 0 {
                rx.reserve(n)?;
                rx.bytes.resize(n, 0);
                rx.used = server.recv_slice(&mut rx.bytes).ok()?;
            }
            rx.route = Route::Direct;
        }
        pair.0[1].lock().route = Route::Direct;
        Some(Self { pair, side: 1 })
    }

    fn tx(&self) -> &SpinNoIrqLock<Lane> {
        &self.pair.0[self.side]
    }
    fn rx(&self) -> &SpinNoIrqLock<Lane> {
        &self.pair.0[1 - self.side]
    }

    // None selects smoltcp. After switching back, the remaining local
    // prefix must still be read before data from the stack.
    pub fn send(&self, src: &[u8], waker: &Waker, blocking: bool) -> Option<SockResult<usize>> {
        let mut tx = self.tx().lock();
        if tx.route != Route::Direct {
            return None;
        }
        if src.is_empty() {
            return Some(Ok(0));
        }
        let n = if raw::observes_tcp() || src.len() > WINDOW {
            None
        } else if tx.used == WINDOW {
            watch(&mut tx.writers, waker);
            return Some(Err(SysError::EAGAIN));
        } else {
            tx.put(src)
        };
        let Some(n) = n else {
            tx.route = Route::Stack;
            let writers = core::mem::take(&mut tx.writers);
            drop(tx);
            wake(writers);
            return None;
        };
        if blocking && n < src.len() {
            watch(&mut tx.writers, waker);
        }
        let readers = core::mem::take(&mut tx.readers);
        drop(tx);
        wake(readers);
        Some(Ok(n))
    }

    pub fn available(&self) -> usize {
        self.rx().lock().used
    }

    pub fn recv(&self, dst: &mut [u8], waker: Option<&Waker>) -> Option<usize> {
        let mut rx = self.rx().lock();
        if rx.used == 0 {
            // Register even before accept: the first read may already be
            // sleeping on the original socket when the peer accepts.
            if let Some(waker) = waker.filter(|_| rx.route != Route::Stack) {
                watch(&mut rx.readers, waker);
            }
            return None;
        }
        let n = rx.take(dst);
        let writers = core::mem::take(&mut rx.writers);
        drop(rx);
        wake(writers);
        Some(n)
    }

    pub fn readiness(&self, waker: &Waker) -> (bool, bool) {
        let mut rx = self.rx().lock();
        let readable = rx.used != 0;
        if !readable && rx.route != Route::Stack {
            watch(&mut rx.readers, waker);
        }
        drop(rx);
        let mut tx = self.tx().lock();
        let full = tx.route == Route::Direct && tx.used == WINDOW;
        if full {
            watch(&mut tx.writers, waker);
        }
        (readable, full)
    }

    pub fn shutdown(&self, read: bool, write: bool) {
        // The stack continues to signal EOF/reset. Disable future sends
        // before it emits the FIN and wake any writers blocked on space.
        for (lane, end) in [(self.tx(), write), (self.rx(), read)] {
            if !end {
                continue;
            }
            let mut lane = lane.lock();
            lane.route = Route::Stack;
            let writers = core::mem::take(&mut lane.writers);
            let readers = core::mem::take(&mut lane.readers);
            drop(lane);
            wake(writers);
            wake(readers);
        }
    }

    pub fn detach(&self, handle: SocketHandle) {
        if self.side == 0 {
            CONNECTORS.lock().remove(&handle);
        }
    }
}
