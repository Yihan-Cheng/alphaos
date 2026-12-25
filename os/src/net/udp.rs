use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use alloc::{sync::Arc, vec::Vec};
use fatfs::{info, warn};
use lwext4_rust::bindings::EEXIST;
use rand::{rngs::SmallRng, Rng, SeedableRng};
use smoltcp::{iface::SocketHandle, socket::{dns::GetQueryResultError, udp::{self, BindError, SendError}}, wire::{IpEndpoint, IpListenEndpoint}};
use spin::{RwLock, Spin};

use crate::{net::{LISTEN_TABLE, PORT_END, PORT_START, SOCK_RAND_SEED}, sync::mutex::{SpinLock, SpinNoIrqLock}, syscall::{SysError, SysResult}, task::current_task, utils::{get_waker, suspend_now, yield_now}};

use super::{addr::{LOCAL_IPV4, is_unspecified, to_endpoint, SockAddr, UNSPECIFIED_LISTEN_ENDPOINT}, socket::{PollState, SockResult}, udp_loopback::{self, Inbox, PeerCache, Reuse}, SocketSetWrapper, SOCKET_SET};

// Keep a bounded yield point for streams of small packets. The receive
// queue retains at most 512 packets, and the byte limit below also bounds
// bursts of larger packets. The regular task time slice still applies.
const LOOPBACK_SEND_BURST: u8 = 64;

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
    received_local: AtomicBool,
    peer_cache: SpinLock<Option<PeerCache>>,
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
            received_local: AtomicBool::new(false),
            peer_cache: SpinLock::new(None),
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

    /// None means no datagram was consumed. Some(true) means the packet
    /// is already sent and the caller must yield once before returning.
    #[inline]
    fn deliver_local(&self, local: IpListenEndpoint, peer: IpEndpoint, data: &[u8]) -> Option<bool> {
        let queued = udp_loopback::deliver_cached(local, peer, data, &self.peer_cache)?;
        Some(self.yield_after_queue(queued))
    }

    #[inline]
    fn yield_after_queue(&self, queued: usize) -> bool {
        queued >= 384 * 1024 ||
            self.loopback_datagrams.fetch_add(1, Ordering::Relaxed) % LOOPBACK_SEND_BURST
                == LOOPBACK_SEND_BURST - 1
    }

    #[cfg(not(feature = "smp"))]
    pub(crate) fn transfer_datagram(&self, task: &crate::task::task::TaskControlBlock,
        ptr: usize, len: usize, send: bool) -> Option<(usize, bool)>
    {
        use crate::config::PAGE_SIZE;
        use hal::constant::{Constant, ConstantsHal};
        if len < 5 * PAGE_SIZE || ptr & (PAGE_SIZE - 1) != 0 || ptr == 0
            || ptr >= Constant::USER_ADDR_SPACE.end || len > Constant::USER_ADDR_SPACE.end - ptr
            || Arc::strong_count(task.get_vm_space()) != 1
        {
            return None;
        }
        let local = (*self.local_endpoint.read())?;
        let vm = &mut task.get_vm_space().lock();
        if send {
            let queued = udp_loopback::deliver_pages(local, self.peer_addr().ok()?,
                &self.peer_cache, vm, ptr, len)?;
            Some((len, self.yield_after_queue(queued)))
        } else {
            let n = self.loopback.receive_pages(vm, ptr, len)?;
            self.received_local.store(true, Ordering::Relaxed);
            Some((n, false))
        }
    }

    #[inline]
    pub(crate) fn try_connected_write(&self, data: &[u8]) -> Option<bool> {
        self.try_bound_write(self.peer_addr().ok()?, data)
    }

    #[inline]
    pub(crate) fn try_bound_write(&self, peer: IpEndpoint, data: &[u8]) -> Option<bool> {
        if peer.port == 0 || peer.addr != LOCAL_IPV4 || data.len() > 65507 {
            return None;
        }
        let local = (*self.local_endpoint.read())?;
        self.deliver_local(local, peer, data)
    }

    pub async fn send_to(&self, data: &[u8], remote_endpoint: IpEndpoint) -> SockResult<usize> {
        if data.len() > 65507 { return Err(SysError::EMSGSIZE); }
        if remote_endpoint.port == 0 || remote_endpoint.addr.is_unspecified() {
            return Err(SysError::EINVAL);
        }
        let bound = *self.local_endpoint.read();
        let local = match bound {
            Some(local) => local,
            None => {
                self.bind(UNSPECIFIED_LISTEN_ENDPOINT)?;
                self.local_endpoint.read().ok_or(SysError::ENOTCONN)?
            }
        };
        if let Some(must_yield) = self.deliver_local(local, remote_endpoint, data) {
            if must_yield {
                yield_now().await;
            }
            return Ok(data.len());
        }
        let waker = get_waker().await;
        let bytes = self.send_when_ready(|| {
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
        self.yield_after_send(remote_endpoint.addr == LOCAL_IPV4, bytes).await;
        Ok(bytes)
    }

    async fn yield_after_send(&self, loopback: bool, bytes: usize) {
        // Bound consecutive delivery so a runnable recipient can drain its queue.
        if !loopback || bytes >= 16 * 1024 ||
            self.loopback_datagrams.fetch_add(1, Ordering::Relaxed) % LOOPBACK_SEND_BURST
                == LOOPBACK_SEND_BURST - 1
        {
            yield_now().await;
        }
    }

    #[inline]
    pub fn loopback_datagram_len(&self) -> Option<usize> {
        self.local_endpoint.read().as_ref()?;
        self.loopback.front_len()
    }

    #[inline]
    pub fn try_loopback_recv(&self, data: &mut [u8], cap: usize) -> Option<(usize, IpEndpoint)> {
        if self.local_endpoint.read().is_none() {
            return None;
        }
        let datagram = self.loopback.try_direct(data, cap)?;
        self.received_local.store(true, Ordering::Relaxed);
        Some(datagram)
    }

    pub async fn recv(&self, data: &mut [u8]) -> SockResult<(usize, IpEndpoint)> {
        if self.local_endpoint.read().is_none() {
            log::debug!("socket send failed: not bound");
            return Err(SysError::ENOTCONN);
        }
        if let Some(datagram) = self.loopback.try_receive(data) {
            self.received_local.store(true, Ordering::Relaxed);
            return Ok(datagram);
        }
        let waker = get_waker().await;
        loop {
            let blocking = !self.is_nonblocking();
            if let Some(datagram) = self.loopback.receive(data, &waker) {
                self.received_local.store(true, Ordering::Relaxed);
                return Ok(datagram);
            }
            // A local sender wakes the reader directly. Only defer scanning
            // the NIC if a near-term network poll is already scheduled.
            let defer_nic = blocking && self.received_local.load(Ordering::Relaxed)
                && !super::raw::observes_udp() && super::NetPollTimer::idle_poll_armed();
            let timestamp = (blocking && !defer_nic).then(|| SOCKET_SET.poll_interfaces());
            let received = SOCKET_SET.with_socket_mut::<udp::Socket, _, _>(self.handle, |socket| {
                if socket.can_recv() {
                    return socket.recv_slice(data).map(|(n, meta)| (n, meta.endpoint))
                        .map_err(|_| SysError::EAGAIN);
                }
                if !socket.is_open() {
                    return Err(SysError::ENOTCONN);
                }
                socket.register_recv_waker(&waker);
                Err(SysError::EAGAIN)
            });
            if let Some(timestamp) = timestamp {
                SOCKET_SET.check_poll(timestamp);
            }
            match received {
                Ok(datagram) => {
                    self.received_local.store(false, Ordering::Relaxed);
                    if datagram.1.addr != LOCAL_IPV4 {
                        yield_now().await;
                    }
                    return Ok(datagram);
                }
                Err(SysError::EAGAIN) if blocking => {
                    // If the timer fired during registration, recheck both
                    // queues before sleeping with no poll outstanding.
                    if defer_nic && !super::NetPollTimer::idle_poll_armed() {
                        continue;
                    }
                    wait_for_socket().await?;
                }
                Err(error) => return Err(error),
            }
        }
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
        self.poll_now(&get_waker().await)
    }

    #[inline]
    pub(super) fn local_tx_ready(&self) -> bool {
        self.peer_endpoint.read().is_some_and(|peer| peer.addr == LOCAL_IPV4)
            && !super::raw::observes_udp()
            && SOCKET_SET.with_socket_mut::<udp::Socket, _, _>(self.handle, |s| s.can_send())
    }

    pub(super) fn poll_now(&self, waker: &core::task::Waker) -> PollState {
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
                socket.register_recv_waker(&waker);
            }
            if !writable {
                log::debug!("[UdpSocket::poll] handle{} can't send now, tx buffer is full", self.handle);
                socket.register_send_waker(&waker);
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

    async fn send_when_ready<F, R>(&self, mut send: F) -> SockResult<R>
    where
        F: FnMut() -> SockResult<R>,
    {
        if self.is_nonblocking() {
            return send();
        }
        loop {
            let timestamp = SOCKET_SET.poll_interfaces();
            let result = send();
            SOCKET_SET.check_poll(timestamp);
            match result {
                Err(SysError::EAGAIN) => wait_for_socket().await?,
                other => return other,
            }
        }
    }
}

async fn wait_for_socket() -> SockResult<()> {
    suspend_now().await;
    let task = current_task().unwrap();
    if task.signal_work.load(Ordering::Acquire)
        && task.with_sig_manager(|manager| manager.check_pending_flag(!manager.blocked_sigs))
    {
        return Err(SysError::EINTR);
    }
    Ok(())
}

impl Drop for UdpSocket {
    fn drop(&mut self) {
        log::debug!("[UdpSocket::drop] handle {} dropped", self.handle);
        self.shutdown().ok();
        SOCKET_SET.remove(self.handle);
    }
}