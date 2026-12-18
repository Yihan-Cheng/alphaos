use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use alloc::{sync::Arc, vec::Vec};
use fatfs::{info, warn};
use lwext4_rust::bindings::EEXIST;
use rand::{rngs::SmallRng, Rng, SeedableRng};
use smoltcp::{iface::SocketHandle, socket::{dns::GetQueryResultError, udp::{self, BindError, SendError}}, wire::{IpEndpoint, IpListenEndpoint}};
use spin::{RwLock, Spin};

use crate::{net::{LISTEN_TABLE, PORT_END, PORT_START, SOCK_RAND_SEED}, sync::mutex::SpinNoIrqLock, syscall::{SysError, SysResult}, task::current_task, utils::{get_waker, suspend_now, yield_now}};

use super::{addr::{LOCAL_IPV4, is_unspecified, to_endpoint, SockAddr, UNSPECIFIED_LISTEN_ENDPOINT}, socket::{PollState, SockResult}, udp_loopback::{self, Datagram, Inbox, Reuse}, SocketSetWrapper, SOCKET_SET};

const LOOPBACK_SEND_BURST: u8 = 8;

pub struct UdpSocket {
    /// socket handle
    handle: SocketHandle,
    /// local endpoint
    local_endpoint: RwLock<Option<IpListenEndpoint>>,
    /// remote endpoint
    peer_endpoint: RwLock<Option<IpEndpoint>>,
    /// nonblock flag
    nonblock_flag: AtomicBool,
    /// reuse flag
    reuse_addr_flag: AtomicBool,
    reuse_port_flag: AtomicBool,
    loopback: Arc<Inbox>,
    loopback_datagrams: AtomicU8,
}

impl UdpSocket {
    /// create a new UdpSocket
    pub fn new() -> Self {
        let socket = SocketSetWrapper::new_udp_socket();
        let handle = SOCKET_SET.add_socket(socket);
        Self {
            handle,
            local_endpoint: RwLock::new(None),
            peer_endpoint: RwLock::new(None),
            nonblock_flag: AtomicBool::new(false),
            reuse_addr_flag: AtomicBool::new(false),
            reuse_port_flag: AtomicBool::new(false),
            loopback: Arc::new(Inbox::new()),
            loopback_datagrams: AtomicU8::new(0),
        }
    }
    /// check if the nonblock flag is nonblock
    pub fn is_nonblocking(&self) -> bool {
        self.nonblock_flag.load(core::sync::atomic::Ordering::Acquire)
    }
    /// get reuse addr flag
    pub fn get_reuse_addr(&self) -> bool {
        self.reuse_addr_flag.load(core::sync::atomic::Ordering::Acquire)
    }
    /// set reuse addr flag
    pub fn set_reuse_addr(&self, reuse_flag: bool) {
        self.reuse_addr_flag.store(reuse_flag, core::sync::atomic::Ordering::Release)
    }

    pub fn get_reuse_port(&self) -> bool {
        self.reuse_port_flag.load(Ordering::Acquire)
    }

    pub fn set_reuse_port(&self, enabled: bool) {
        self.reuse_port_flag.store(enabled, Ordering::Release);
    }

    pub fn set_ttl(&self, ttl: u8) {
        let handle = self.handle;
        SOCKET_SET.with_socket_mut::<smoltcp::socket::udp::Socket, _,_>(handle, |socket| {
            socket.set_hop_limit(Some(ttl));
        }); 
    }
}

/// Sock impl
impl UdpSocket {
    /// bind the socket to a local endpoint
    pub fn bind(&self, mut local_endpoint: IpListenEndpoint) -> SockResult<()> {
        let mut local_addr = self.local_endpoint.write();
        if local_endpoint.port == 0 {
            local_endpoint.port = self.get_ephemeral_port()?;
        } 
        if local_addr.is_some() {
            return Err(SysError::EINVAL);
        }
        let reuse = Reuse { addr: self.get_reuse_addr(), port: self.get_reuse_port() };
        udp_loopback::register(&self.loopback, local_endpoint, reuse)?;
        let bound = SOCKET_SET.with_socket_mut::<smoltcp::socket::udp::Socket, _, _>(
            self.handle,
            |socket| socket.bind(local_endpoint),
        );
        if let Err(error) = bound {
            udp_loopback::unregister(&self.loopback, local_endpoint.port);
            return Err(match error {
                BindError::InvalidState => SysError::EEXIST,
                BindError::Unaddressable => SysError::EINVAL,
            });
        }
        *local_addr = Some(local_endpoint);
        log::debug!(
            "[Udpsocket::bind] handle {} bound on {local_endpoint}",
            self.handle
        );
        Ok(())
    }
    /// Change the blocking mode for subsequent socket operations.
    pub fn set_nonblocking(&self, enabled: bool) {
        self.nonblock_flag.store(enabled, core::sync::atomic::Ordering::Release);
    }
    /// connect remote endpoint
    pub fn connect(&self, addr: IpEndpoint) -> SockResult<()> {
        if self.local_endpoint.read().is_none() {
            self.bind(UNSPECIFIED_LISTEN_ENDPOINT)?;
        }
        let mut peer_addr = self.peer_endpoint.write();
        let local = self.local_endpoint.read().ok_or(SysError::ENOTCONN)?;
        udp_loopback::connect(&self.loopback, local.port, addr);
        *peer_addr = Some(addr);
        Ok(())
    }
    /// get the peer endpoint
    pub fn peer_addr(&self) -> SockResult<IpEndpoint> {
        match self.peer_endpoint.try_read() {
            Some(addr) => addr.ok_or(SysError::ENOTCONN),
            None => Err(SysError::ENOTCONN),
        }
    }
    /// get the local endpoint
    pub fn local_addr(&self) -> SockResult<IpEndpoint> {
        match self.local_endpoint.try_read() {
            Some(addr) => {
                addr.ok_or(SysError::ENOTCONN).map(to_endpoint)
            }
            None => Err(SysError::ENOTCONN),
        }
    }
    /// send data to the peer
    pub async fn send(&self, data: &[u8]) -> SockResult<usize> {
        self.send_to(data, self.peer_addr()?).await
    }

    pub async fn send_to(&self, data: &[u8], remote_endpoint: IpEndpoint) -> SockResult<usize> {
        if remote_endpoint.port == 0 || remote_endpoint.addr.is_unspecified() {
            return Err(SysError::EINVAL);
        }
        let bound = *self.local_endpoint.read();
        let local = if let Some(local) = bound {
            local
        } else {
            self.bind(UNSPECIFIED_LISTEN_ENDPOINT)?;
            self.local_endpoint.read().ok_or(SysError::ENOTCONN)?
        };
        use udp_loopback::Delivery;
        match udp_loopback::deliver(local, remote_endpoint, data)? {
            Delivery::Stack => {}
            delivery => {
                // Wake on the first datagram. Let a sender fill other empty
                // queues before switching, but hand off on observed backlog.
                let backlog = matches!(delivery, Delivery::Queued { backlog: true });
                self.yield_after_send(true, backlog && data.len() >= 16 * 1024).await;
                return Ok(data.len());
            }
        }
        let waker = get_waker().await;
        let bytes = self.block_on(|| {
            SOCKET_SET.with_socket_mut::<smoltcp::socket::udp::Socket,_,_>(self.handle, |socket| {
                if socket.can_send() {
                    socket
                    .send_slice(data, remote_endpoint)
                    .map_err(|e|match e {
                         SendError::BufferFull => {
                            log::debug!("socket send() failed, {e:?}");
                             socket.register_send_waker(&waker);
                             SysError::EAGAIN
                         }
                         SendError::Unaddressable => {
                             log::debug!("socket send() failed, {e:?}");
                             SysError::ECONNREFUSED
                         }
                     })?;
                    Ok(data.len())
                }else {
                    log::debug!(
                        "[UdpSocket::send_to] handle{} can't send now, tx buffer is full",
                        self.handle
                    );
                    socket.register_send_waker(&waker);
                    Err(SysError::EAGAIN)
                }
            })
        }).await?;
        if self.is_nonblocking() {
            let timestamp = SOCKET_SET.poll_interfaces();
            SOCKET_SET.check_poll(timestamp);
        }
        self.yield_after_send(remote_endpoint.addr == LOCAL_IPV4, bytes >= 16 * 1024).await;
        Ok(bytes)
    }

    async fn yield_after_send(&self, loopback: bool, large_backlog: bool) {
        // Bound consecutive delivery so a runnable recipient can drain its queue.
        if !loopback || large_backlog ||
            self.loopback_datagrams.fetch_add(1, Ordering::Relaxed) % LOOPBACK_SEND_BURST
                == LOOPBACK_SEND_BURST - 1
        {
            yield_now().await;
        }
    }

    /// Own the packet across the wait. No user slice or socket lock has
    /// to survive a suspension, and recvfrom copies only the delivered bytes.
    pub(crate) async fn recv_datagram(&self) -> SockResult<Datagram> {
        if self.local_endpoint.read().is_none() {
            return Err(SysError::ENOTCONN);
        }
        let waker = get_waker().await;
        loop {
            if let Some(packet) = self.loopback.take(&waker) {
                return Ok(packet);
            }
            // Recheck the local queue first on every wake. Coalesce idle
            // interface polls, but keep the stack waker even for wildcard
            // sockets receiving a mix of local and device traffic.
            let nonblock = self.is_nonblocking();
            if !nonblock && !super::NetPollTimer::idle_poll_pending() {
                let timestamp = SOCKET_SET.poll_interfaces();
                SOCKET_SET.check_poll(timestamp);
            }
            let packet = SOCKET_SET.with_socket_mut::<smoltcp::socket::udp::Socket, _, _>(
                self.handle, |socket| {
                    if socket.can_recv() {
                        let (data, meta) = socket.recv().map_err(|_| SysError::EAGAIN)?;
                        Ok(Some(Datagram::new(meta.endpoint, data)))
                    } else if !socket.is_open() {
                        Err(SysError::ENOTCONN)
                    } else if nonblock {
                        Err(SysError::EAGAIN)
                    } else {
                        socket.register_recv_waker(&waker);
                        Ok(None)
                    }
                },
            )?;
            if let Some(packet) = packet {
                if packet.parts().0.addr != LOCAL_IPV4 {
                    yield_now().await;
                }
                return Ok(packet);
            }
            // Arm before sleeping, under the same lock as signal delivery.
            // An ignored signal must not turn an empty receive into EINTR.
            let interrupted = || {
                let task = current_task().unwrap();
                let mut manager = task.sig_manager.lock();
                let mask = !manager.get_sigmask() & !manager.ignored_sets();
                manager.wake_sigs = mask;
                manager.check_pending_flag(mask)
            };
            if interrupted() {
                return Err(SysError::EINTR);
            }
            suspend_now().await;
            if interrupted() {
                return Err(SysError::EINTR);
            }
        }
    }

    pub async fn recv(&self, data: &mut [u8]) -> SockResult<(usize, IpEndpoint)> {
        let packet = self.recv_datagram().await?;
        let (peer, payload) = packet.parts();
        let n = data.len().min(payload.len());
        data[..n].copy_from_slice(&payload[..n]);
        Ok((n, peer))
    }

    pub fn shutdown(&self) -> SockResult<()> {
        if let Some(endpoint) = self.local_endpoint.read().as_ref() {
            udp_loopback::unregister(&self.loopback, endpoint.port);
        }
        self.loopback.close();
        SOCKET_SET.with_socket_mut::<smoltcp::socket::udp::Socket,_,_>(self.handle, |socket| {
            socket.close();
        });
        let timestamp = SOCKET_SET.poll_interfaces();
        SOCKET_SET.check_poll(timestamp);
        Ok(())
    }
    pub async fn poll(&self) -> PollState {
        self.poll_ready(&get_waker().await)
    }

    pub(crate) fn poll_ready(&self, waker: &core::task::Waker) -> PollState {
        if self.local_endpoint.read().is_none() {
            return PollState{
                readable: false,
                writable: false,
                hangup: false,
            };
        }
        let local_readable = self.loopback.readable(waker);
        SOCKET_SET.with_socket_mut::<smoltcp::socket::udp::Socket, _, _>(self.handle, |socket|{
            let readable = local_readable || socket.can_recv();
            let writable = socket.can_send();
            if !readable {
                log::debug!("[UdpSocket::poll] handle{} can't recv now, rx buffer is empty", self.handle);
                socket.register_recv_waker(waker);
            }
            if !writable {
                log::debug!("[UdpSocket::poll] handle{} can't send now, tx buffer is full", self.handle);
                socket.register_send_waker(waker);
            }
            PollState {
                readable,
                writable,
                hangup: false,
            }
        })
    }
}


impl UdpSocket {
    fn get_ephemeral_port(&self) -> SockResult<u16> {
        const PORT_START: u16 = 0xc000;
        const PORT_END: u16 = 0xffff;
        static CURR: SpinNoIrqLock<u16> = SpinNoIrqLock::new(PORT_START);
        let mut curr = CURR.lock();
        let mut tries = 0;
        // TODO: more robust
        while tries <= PORT_END - PORT_START {
            let port = *curr;
            if *curr == PORT_END {
                *curr = PORT_START;
            } else {
                *curr += 1;
            }
            if !udp_loopback::port_in_use(port) {
                return Ok(port);
            }
            tries += 1;
        }
        log::debug!("no avaliable ports!");
        Err(SysError::EADDRINUSE)
    }

    async fn block_on<F, R>(&self, mut f: F) -> SockResult<R>
    where
        F: FnMut() -> SockResult<R>,
    {
        if self.is_nonblocking() {
            f()
        }else {
            loop {
                let timestamp = SOCKET_SET.poll_interfaces();
                let ret = f();
                SOCKET_SET.check_poll(timestamp);
                match ret {
                    Ok(r) => return Ok(r),
                    Err(SysError::EAGAIN) => {
                        log::debug!("[UdpSocket::block_on] handle, EAGAIN, suspend now");
                        suspend_now().await;
                        let task = current_task().unwrap();
                        let has_signal_flag = task.with_sig_manager(|sig_manager| {
                            let block_sig = sig_manager.blocked_sigs;
                            sig_manager.check_pending_flag(!block_sig)
                        });
                        if has_signal_flag {
                            log::debug!("[block_on] has signal flag, return EINTR");
                            return Err(SysError::EINTR);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }
}

impl Drop for UdpSocket {
    fn drop(&mut self) {
        log::debug!("[UdpSocket::drop] handle {} dropped", self.handle);
        self.shutdown().ok();
        SOCKET_SET.remove(self.handle);
    }
}