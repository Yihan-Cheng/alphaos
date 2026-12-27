// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
use alloc::{boxed::Box, collections::VecDeque, sync::{Arc, Weak}, vec::Vec};
use fatfs::{info, warn};
use core::{
    ops::{Deref, DerefMut},
    task::Waker,
};
use smoltcp::{
    iface::{SocketHandle, SocketSet},
    socket::tcp::{self, State},
    wire::{IpAddress, IpEndpoint, IpListenEndpoint},
};

use crate::{net::SocketSetWrapper, sync::mutex::SpinNoIrqLock, syscall::sys_error::SysError};

use super::{socket::SockResult, tcp_loopback::LoopbackEnd, LISTEN_QUEUE_SIZE, SOCKET_SET};

pub enum AcceptConn {
    Smoltcp(SocketHandle, (IpEndpoint, IpEndpoint)),
    Loopback(LoopbackEnd, (IpEndpoint, IpEndpoint)),
}

/// u16 num 
const PORT_NUM: usize = 65536;
/// entry for listen table
struct ListenEntry{
    /// ip endpoint that listen on
    listen_endpoint: IpListenEndpoint,
    /// temporary holding area for half-open connections
    /// —that is, connection requests that have received a SYN from a client, 
    /// but have not yet completed the three-way handshake.
    syn_queue: VecDeque<SocketHandle>,
    /// ready in-kernel IPv4 loopback connections
    loopback_queue: VecDeque<(LoopbackEnd, (IpEndpoint, IpEndpoint))>,
    /// waker for waiting for incoming connection
    waker: Waker,
}

impl ListenEntry {
    pub fn new(listen_endpoint: IpListenEndpoint, waker: &Waker) -> Self {
        Self {
            listen_endpoint,
            syn_queue: VecDeque::with_capacity(LISTEN_QUEUE_SIZE),
            loopback_queue: VecDeque::new(),
            waker: waker.clone(),
        }
    }
    /// check if the listen entry can accept incoming connection
    fn can_accept(&self, dst: IpAddress) -> bool {
        match self.listen_endpoint.addr {
            Some(addr) => {
                if addr == dst {
                    return true;
                }
                if let IpAddress::Ipv6(v6) = addr {
                    if v6.is_unspecified()  || (dst.as_bytes().len() == 4 && v6.is_ipv4_mapped() && v6.as_bytes()[12..] == dst.as_bytes()[..]){ 
                        return true;
                    }
                }
                false
            },
            None => true,
        }
    }
    /// get self waker wake
    pub fn wake(self) {
        self.waker.wake_by_ref()
    }
}

impl Drop for ListenEntry {
    fn drop(&mut self) {
        for &handle in &self.syn_queue {
            SOCKET_SET.remove(handle);
        }
    }
}

// Only local connections that missed after yielding use this table.
// No socket or task is kept alive by an abandoned wait. A full table
// falls back to the same bounded timer and final lookup.
const START_WAITERS: usize = 32;
type ListenerWaiter = Option<(u16, Weak<Waker>)>;
static STARTING: SpinNoIrqLock<[ListenerWaiter; START_WAITERS]> =
    SpinNoIrqLock::new([const { None }; START_WAITERS]);

/// A table for managing TCP listen ports.
/// Each index corresponds to a specific port number.
pub struct ListenTable {
    inner: Box<[SpinNoIrqLock<Option<Box<ListenEntry>>>]>,
}

impl ListenTable {
    /// Create a new empty `ListenTable`.
    pub fn new() -> Self {
        let inner = unsafe {
            let mut buf = Box::new_uninit_slice(PORT_NUM);
            for i in 0..PORT_NUM {
                buf[i].write(SpinNoIrqLock::new(None));
            }
            buf.assume_init()
        };
        Self { inner }
    }
    /// check if a port can listen
    pub fn can_listen(&self, port: u16) -> bool {
        self.inner[port as usize].lock().is_none()
    }
    pub(super) async fn wait_for_listener(&'static self, port: u16, delay: core::time::Duration) {
        use core::{future::poll_fn, task::Poll};
        use crate::timer::timed_task::TimedTaskFuture;
        let mut token: Option<Arc<Waker>> = None;
        let ready = poll_fn(move |cx| {
            // Check and register under the same lock used to publish the
            // listener. No lock survives the poll, including cancellation.
            let entry = self.inner[port as usize].lock();
            if entry.is_some() { return Poll::Ready(()); }
            if !token.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                token = None;
                let mut waiting = STARTING.lock();
                if let Some(slot) = waiting.iter_mut().find(|slot|
                    slot.as_ref().is_none_or(|(_, weak)| weak.strong_count() == 0))
                {
                    let w = Arc::new(cx.waker().clone());
                    *slot = Some((port, Arc::downgrade(&w)));
                    token = Some(w);
                }
            }
            Poll::Pending
        });
        let _ = TimedTaskFuture::new(delay, ready).await;
    }

    /// set a port listen
    pub fn listen(&self, listen_endpoint: IpListenEndpoint, waker: &Waker)-> SockResult<()> {
        let port = listen_endpoint.port;
        let mut entry = self.inner[port as usize].lock();
        if entry.is_none() {
            *entry = Some(Box::new(ListenEntry::new(listen_endpoint, waker)));
            drop(entry);
            let mut wake = [const { None }; START_WAITERS];
            let mut n = 0;
            {
                let mut waiting = STARTING.lock();
                for slot in waiting.iter_mut() {
                    if slot.as_ref().is_some_and(|(p, _)| *p == port) {
                        if let Some((_, token)) = slot.take() {
                            wake[n] = Some(token);
                            n += 1;
                        }
                    }
                }
            }
            for token in wake[..n].iter().flatten() {
                if let Some(w) = token.upgrade() { w.wake_by_ref(); }
            }
            Ok(())
        }
        else {
            // the entry shouldn't be listened before
            Err(SysError::EADDRINUSE)
        }
    }
    /// unlisten a port, used in shutdown a socket
    pub fn unlisten(&self, port: u16) {
        log::debug!("TCP socket unlisten on {}", port);
        if let Some(entry) = self.inner[port as usize].lock().take() {
            entry.wake()
        }
    }
    /// Fast-path in-kernel loopback TCP connect directly into a listening port.
    pub fn connect_loopback(&self, local: IpEndpoint, remote: IpEndpoint) -> Option<LoopbackEnd> {
        let (client, wake) = {
            let mut listener = self.inner[remote.port as usize].lock();
            let entry = listener.as_mut()?;
            if !entry.can_accept(remote.addr) || entry.loopback_queue.len() >= LISTEN_QUEUE_SIZE {
                return None;
            }
            let (client, server) = LoopbackEnd::new_pair();
            entry.loopback_queue.push_back((server, (remote, local)));
            (client, entry.waker.clone())
        };
        wake.wake();
        Some(client)
    }

    /// Non-blocking pop of an already queued loopback connection without polling smoltcp.
    pub fn try_accept_loopback(&self, port: u16) -> Option<(LoopbackEnd, (IpEndpoint, IpEndpoint))> {
        let mut guard = self.inner[port as usize].lock();
        let entry = guard.as_mut()?;
        entry.loopback_queue.pop_front()
    }

    /// accept a connection, check the loopback queue and syn queue and find the available connection
    pub fn accept(&self, port: u16, waker: &Waker) -> SockResult<AcceptConn> {
        if let Some(entry) = self.inner[port as usize].lock().deref_mut() {
            if let Some((end, addr_tuple)) = entry.loopback_queue.pop_front() {
                return Ok(AcceptConn::Loopback(end, addr_tuple));
            }
            let syn_queue = &mut entry.syn_queue;
            let found = syn_queue.iter()
                .enumerate()
                .find_map(|(idx, &handle)| {
                    is_connected(handle).then(|| (idx, get_addr_tuple(handle)))
                });
            let Some((idx, addr_tuple)) = found else {
                entry.waker = waker.clone();
                log::debug!("[Listen Table] no available socket_handle");
                return Err(SysError::EAGAIN);
            };
            if idx > 0 {
                log::debug!(
                    "slow SYN queue enumeration: index = {}, len = {}!",
                    idx,
                    syn_queue.len()
                );
            }
            let handle = syn_queue.swap_remove_front(idx).unwrap();
            log::debug!("TCP socket {}: accepted connection from {}", handle, addr_tuple.0);
            Ok(AcceptConn::Smoltcp(handle, addr_tuple))
        }else {
            log::debug!("[listen table] failed: not listen");
            Err(SysError::EINVAL)
        }
    }
    pub fn can_accept(&self, port: u16, waker: Option<&Waker>) -> bool {
        if let Some(entry) = self.inner[port as usize].lock().deref_mut(){
            if !entry.loopback_queue.is_empty() || entry.syn_queue.iter().any(|&handle| is_connected(handle)) {
                true
            } else {
                if let Some(w) = waker {
                    entry.waker = w.clone();
                }
                false
            }
        }else{
            log::error!("have been set as listening, wouldn't happen");
            false
        }    
    }
    /// handle incoming tcp packet, check if the packet is for a listening port,
    /// and add the connection to the syn queue if possible.
    pub fn handle_coming_packet(
        &self, src: IpEndpoint, dst: IpEndpoint, sockets: &mut SocketSet<'_>,
    ) -> Option<SocketHandle> {
        let mut listener = self.inner[dst.port as usize].lock();
        let entry = listener.as_mut()?;
        if !entry.can_accept(dst.addr) || entry.syn_queue.len() >= LISTEN_QUEUE_SIZE {
            return None;
        }
        let mut socket = SocketSetWrapper::new_tcp_socket(src.addr);
        socket.listen(entry.listen_endpoint).ok()?;
        let handle = sockets.add(socket);
        entry.syn_queue.push_back(handle);
        entry.waker.wake_by_ref();
        Some(handle)
    }

}

fn is_connected(handle: SocketHandle) -> bool {
    SOCKET_SET.with_socket::<tcp::Socket,_,_>(handle, |socket| {
        !matches!(socket.state(), State::Listen | State::SynReceived)
    })
}

fn get_addr_tuple(handle: SocketHandle) -> (IpEndpoint, IpEndpoint) {
    SOCKET_SET.with_socket::<tcp::Socket, _, _>(handle, |socket| {
        (
            socket.local_endpoint().unwrap(),
            socket.remote_endpoint().unwrap(),
        )
    })
}
