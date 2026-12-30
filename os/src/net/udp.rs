// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lwext4_rust via PACTHEMAN123/ext4fs @ 6de4d23 (see Cargo.lock and THIRD_PARTY.md).
// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use alloc::{sync::Arc, vec::Vec};
use fatfs::{info, warn};
use lwext4_rust::bindings::EEXIST;
use rand::{rngs::SmallRng, Rng, SeedableRng};
use smoltcp::{iface::SocketHandle, socket::{dns::GetQueryResultError, udp::{self, BindError, SendError}}, wire::{IpEndpoint, IpListenEndpoint}};
use spin::{RwLock, Spin};

use crate::{net::{LISTEN_TABLE, PORT_END, PORT_START, SOCK_RAND_SEED}, sync::mutex::{SpinLock, SpinNoIrqLock}, syscall::{SysError, SysResult}, task::current_task, utils::{get_waker, suspend_now, yield_now}};

use super::{addr::{LOCAL_IPV4, is_unspecified, to_endpoint, SockAddr, UNSPECIFIED_LISTEN_ENDPOINT}, socket::{PollState, SockResult}, udp_loopback::{self, Inbox, PeerCache, Reuse}, SocketSetWrapper, SOCKET_SET};

use super::{RCV_SHUTDOWN, SEND_SHUTDOWN, SHUTDOWN_MASK, SHUTRD, SHUTWR, SHUTRDWR};

// Keep a bounded yield point for streams of small packets. The receive
// queue retains at most 512 packets, and the byte limit below also bounds
// bursts of larger packets. The regular task time slice still applies.
const LOOPBACK_SEND_BURST: u8 = 64;

pub struct UdpSocket {
    /// socket handle
    handle: SocketHandle,
    /// local endpoint
    local_endpoint: RwLock<Option<IpListenEndpoint>>,
    // A successful bind is immutable. Publish its loopback eligibility
    // once instead of taking the endpoint RwLock on every local packet.
    // Zero means unbound, u32::MAX means a non-loopback address.
    bound_port: AtomicU32,
    shutdown_mask: AtomicU8,
    /// remote endpoint
    peer_endpoint: RwLock<Option<IpEndpoint>>,
    // Nonzero only for a connected IPv4 loopback peer. A reconnect
    // publishes the new route while holding the peer writer lock.
    local_peer_port: AtomicU32,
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
            bound_port: AtomicU32::new(0),
            shutdown_mask: AtomicU8::new(0),
            peer_endpoint: RwLock::new(None),
            local_peer_port: AtomicU32::new(0),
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
        let port = if local_endpoint.addr.is_some_and(|a| a != LOCAL_IPV4) {
            u32::MAX
        } else {
            u32::from(local_endpoint.port)
        };
        self.bound_port.store(port, Ordering::Release);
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
        let port = if addr.addr == LOCAL_IPV4 { u32::from(addr.port) } else { 0 };
        self.local_peer_port.store(port, Ordering::Release);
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

    #[inline]
    fn loopback_peer(&self) -> Option<IpEndpoint> {
        let port = self.local_peer_port.load(Ordering::Acquire);
        if port == 0 { return None; }
        Some(IpEndpoint::new(LOCAL_IPV4, port as u16))
    }

    #[inline]
    fn write_closed(&self) -> bool {
        self.shutdown_mask.load(Ordering::Acquire) & SEND_SHUTDOWN != 0
    }

    #[inline]
    fn loopback_source(&self) -> Option<IpListenEndpoint> {
        let port = self.bound_port.load(Ordering::Acquire);
        if port == 0 || port > u16::MAX as u32 { return None; }
        // Both wildcard and loopback binds use the local route address
        // as their packet source. getsockname still uses the real bind.
        Some(IpListenEndpoint { addr: Some(LOCAL_IPV4), port: port as u16 })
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
        let local = self.loopback_source()?;
        let vm = &mut task.get_vm_space().lock();
        if send {
            if self.write_closed() { return None; }
            let queued = udp_loopback::deliver_pages(local, self.loopback_peer()?,
                &self.peer_cache, vm, ptr, len)?;
            Some((len, self.yield_after_queue(queued)))
        } else {
            let n = self.loopback.receive_pages(vm, ptr, len)?;
            self.received_local.store(true, Ordering::Relaxed);
            Some((n, false))
        }
    }

    #[cfg(not(feature = "smp"))]
    // Named sends have checked the IPv4 loopback address. For a
    // connected send, only local_peer_port can authorize this route.
    pub(crate) fn append_resident(&self, local_dst: Option<u16>, data: &[u8]) -> Option<usize> {
        if self.write_closed() { return None; }
        let dst = local_dst.unwrap_or_else(|| self.local_peer_port.load(Ordering::Acquire) as u16);
        let source = self.bound_port.load(Ordering::Acquire);
        if dst == 0 || source == 0 || source > u16::MAX as u32 { return None; }
        let seq = self.loopback_datagrams.load(Ordering::Relaxed);
        if seq % LOOPBACK_SEND_BURST == LOOPBACK_SEND_BURST - 1 { return None; }
        udp_loopback::append_resident(source as u16, dst, data,
            &self.peer_cache, 384 * 1024)?;
        self.loopback_datagrams.store(seq.wrapping_add(1), Ordering::Relaxed);
        Some(data.len())
    }

    #[cfg(not(feature = "smp"))]
    pub(crate) fn pop_resident(&self, dst: &mut [u8]) -> Option<(usize, u16)> {
        if self.bound_port.load(Ordering::Acquire) == 0 { return None; }
        let result = self.loopback.pop_resident(dst)?;
        self.received_local.store(true, Ordering::Relaxed);
        Some(result)
    }

    #[inline]
    pub(crate) fn try_connected_write(&self, data: &[u8]) -> Option<bool> {
        self.try_bound_write(self.loopback_peer()?, data)
    }

    #[inline]
    pub(crate) fn try_bound_write(&self, peer: IpEndpoint, data: &[u8]) -> Option<bool> {
        if self.write_closed() || peer.port == 0 || peer.addr != LOCAL_IPV4 || data.len() > 65507 {
            return None;
        }
        let local = self.loopback_source()?;
        self.deliver_local(local, peer, data)
    }

    pub async fn send_to(&self, data: &[u8], remote_endpoint: IpEndpoint) -> SockResult<usize> {
        self.send_to_flags(data, remote_endpoint, false).await
    }

    pub(crate) async fn send_to_flags(&self, data: &[u8], remote_endpoint: IpEndpoint,
        dontwait: bool) -> SockResult<usize> {
        if let Some(must_yield) = self.start_send_to(data, remote_endpoint)? {
            if must_yield { yield_now().await; }
            return Ok(data.len());
        }
        self.send_via_nic(data, remote_endpoint, dontwait).await
    }

    // Synchronous even on first bind. Some means the packet is consumed
    // and only a possible yield remains. None requires a stable NIC buffer.
    pub(crate) fn start_send_to(&self, data: &[u8], remote_endpoint: IpEndpoint)
        -> SockResult<Option<bool>>
    {
        if self.write_closed() { return Err(SysError::EPIPE); }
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
        Ok(self.deliver_local(local, remote_endpoint, data))
    }

    pub(crate) async fn send_via_nic(&self, data: &[u8], remote_endpoint: IpEndpoint,
        dontwait: bool) -> SockResult<usize> {
        let waker = get_waker().await;
        let blocking = !dontwait && !self.is_nonblocking();
        let bytes = self.send_when_ready(blocking, &waker, || {
            if self.write_closed() { return Err(SysError::EPIPE); }
            SOCKET_SET.with_socket_mut::<smoltcp::socket::udp::Socket,_,_>(self.handle, |socket| {
                if socket.can_send() {
                    socket
                    .send_slice(data, remote_endpoint)
                    .map_err(|e|match e {
                         SendError::BufferFull => {
                            log::debug!("socket send() failed, {e:?}");
                             if blocking { socket.register_send_waker(&waker); }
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
                    if blocking { socket.register_send_waker(&waker); }
                    Err(SysError::EAGAIN)
                }
            })
        }).await?;
        if !blocking {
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
        if self.bound_port.load(Ordering::Acquire) == 0 { return None; }
        self.loopback.front_len()
    }

    #[inline]
    pub fn try_loopback_recv(&self, data: &mut [u8], cap: usize) -> Option<(usize, IpEndpoint)> {
        if self.bound_port.load(Ordering::Acquire) == 0 { return None; }
        let datagram = self.loopback.try_direct(data, cap)?;
        self.received_local.store(true, Ordering::Relaxed);
        Some(datagram)
    }

    // A blocked recvfrom needs no buffer until there is a datagram.
    // UP only: no other receiver can run between this poll and the
    // caller's synchronous length check. NIC data and shutdown are
    // always handled by the normal path; never consume a packet here.
    #[cfg(not(feature = "smp"))]
    pub(crate) async fn wait_local_packet(&self) -> SockResult<()> {
        if !self.received_local.load(Ordering::Relaxed) || self.is_nonblocking()
            || super::raw::observes_udp()
        {
            return Ok(());
        }
        let waker = get_waker().await;
        if self.register_both(&waker) {
            wait_for_socket().await?;
        }
        Ok(())
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn peek_or_wait(&self, waker: &core::task::Waker) -> Option<usize> {
        if self.bound_port.load(Ordering::Acquire) == 0 { return Some(0); }
        if !self.received_local.load(Ordering::Relaxed) || self.is_nonblocking()
            || super::raw::observes_udp()
        {
            return Some(self.loopback.front_len().unwrap_or(0));
        }
        if let Some(len) = self.loopback.peek_or_arm(Some(waker)) { return Some(len); }
        if self.arm_nic(waker) { None } else { Some(0) }
    }

    #[cfg(not(feature = "smp"))]
    fn register_both(&self, waker: &core::task::Waker) -> bool {
        !self.loopback.readable(waker) && self.arm_nic(waker)
    }

    #[cfg(not(feature = "smp"))]
    fn arm_nic(&self, waker: &core::task::Waker) -> bool {
        let armed = SOCKET_SET.with_socket_mut::<udp::Socket, _, _>(self.handle, |socket| {
            if socket.can_recv() || !socket.is_open() { return false; }
            socket.register_recv_waker(waker);
            true
        });
        // Check the timer once, after arming both sources. An expired
        // deadline still forces the ordinary path to poll immediately.
        armed && super::NetPollTimer::idle_poll_armed()
    }

    pub async fn recv(&self, data: &mut [u8]) -> SockResult<(usize, IpEndpoint)> {
        self.recv_flags(data, false).await
    }

    pub(crate) async fn recv_flags(&self, data: &mut [u8], dontwait: bool) -> SockResult<(usize, IpEndpoint)> {
        if self.bound_port.load(Ordering::Acquire) == 0 {
            log::debug!("socket send failed: not bound");
            return Err(SysError::ENOTCONN);
        }
        let waker = get_waker().await;
        loop {
            let blocking = !dontwait && !self.is_nonblocking();
            let packet = if blocking {
                self.loopback.receive(data, &waker)
            } else {
                self.loopback.try_receive(data)
            };
            if let Some(datagram) = packet {
                self.received_local.store(true, Ordering::Relaxed);
                return Ok(datagram);
            }
            // A closed receiver drains packets accepted before SHUT_RD.
            if self.shutdown_mask.load(Ordering::Acquire) & RCV_SHUTDOWN != 0 {
                return Ok((0, self.peer_addr()?));
            }
            // A local sender wakes the reader directly. Only defer scanning
            // the NIC if a near-term network poll is already scheduled.
            let defer_nic = blocking && self.received_local.load(Ordering::Relaxed)
                && !super::raw::observes_udp() && super::NetPollTimer::idle_poll_armed();
            let timestamp = (!defer_nic).then(|| SOCKET_SET.poll_interfaces());
            let received = SOCKET_SET.with_socket_mut::<udp::Socket, _, _>(self.handle, |socket| {
                if socket.can_recv() {
                    return socket.recv_slice(data).map(|(n, meta)| (n, meta.endpoint))
                        .map_err(|_| SysError::EAGAIN);
                }
                if !socket.is_open() {
                    return Err(SysError::ENOTCONN);
                }
                if blocking { socket.register_recv_waker(&waker); }
                Err(SysError::EAGAIN)
            });
            if let Some(timestamp) = timestamp {
                SOCKET_SET.check_poll(timestamp);
            }
            match received {
                Ok(datagram) => {
                    self.received_local.store(false, Ordering::Relaxed);
                    if blocking && datagram.1.addr != LOCAL_IPV4 {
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

    pub fn shutdown(&self, how: u8) -> SockResult<()> {
        let mask = match how {
            SHUTRD => RCV_SHUTDOWN,
            SHUTWR => SEND_SHUTDOWN,
            SHUTRDWR => SHUTDOWN_MASK,
            _ => return Err(SysError::EINVAL),
        };
        if self.peer_endpoint.read().is_none() { return Err(SysError::ENOTCONN); }
        // Keep the bind and the underlying socket until the last close.
        self.shutdown_mask.fetch_or(mask, Ordering::AcqRel);
        self.loopback.shutdown(mask);
        Ok(())
    }

    #[inline]
    pub(super) fn hung_up(&self) -> bool {
        self.shutdown_mask.load(Ordering::Acquire) == SHUTDOWN_MASK
    }

    pub(super) fn watch_hangup(&self, waker: &core::task::Waker) -> bool {
        self.loopback.watch_hangup(waker)
    }

    pub async fn poll(&self) -> PollState {
        self.poll_now(&get_waker().await, true, true)
    }

    #[inline]
    pub(super) fn local_tx_ready(&self) -> bool {
        self.local_peer_port.load(Ordering::Acquire) != 0
            && !super::raw::observes_udp()
            && SOCKET_SET.with_socket::<udp::Socket, _, _>(self.handle, |s| s.can_send())
    }

    // A one-shot poll must not replace an existing receiver's smoltcp
    // waker or subscribe a task which may never block. The wait future
    // repeats the probe and registers under the regular queue locks.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(super) fn probe_ready(&self, read: bool, write: bool) -> PollState {
        let closed = self.shutdown_mask.load(Ordering::Acquire);
        let hangup = closed == SHUTDOWN_MASK;
        let readable = read && (closed & RCV_SHUTDOWN != 0 || self.loopback.front_len().is_some());
        let writable = write && (closed & SEND_SHUTDOWN != 0
            || ((!read || readable) && self.local_tx_ready()));
        if (!read || readable) && (!write || writable) {
            return PollState { readable, writable, hangup };
        }
        // Missing direction, possibly external packets or a full TX ring.
        // Poll the NIC before reporting a not-ready snapshot.
        super::poll_interfaces();
        SOCKET_SET.with_socket::<udp::Socket, _, _>(self.handle, |socket| PollState {
            readable: readable || (read && socket.can_recv()),
            writable: writable || (write && socket.can_send()),
            hangup,
        })
    }

    pub(super) fn poll_now(&self, waker: &core::task::Waker, read: bool, write: bool) -> PollState {
        // Even an unbound socket can be bound through another descriptor.
        // Register before checking the NIC so a subsequent local send or
        // shutdown can wake this poll. An unbound sender can auto-bind.
        let local_readable = read && self.loopback.readable(waker);
        let mut ready = SOCKET_SET.with_socket_mut::<smoltcp::socket::udp::Socket, _, _>(self.handle, |socket|{
            let readable = local_readable || socket.can_recv();
            let writable = self.write_closed() || socket.can_send();
            if read && !readable {
                log::debug!("[UdpSocket::poll] handle{} can't recv now, rx buffer is empty", self.handle);
                socket.register_recv_waker(&waker);
            }
            if write && !writable {
                log::debug!("[UdpSocket::poll] handle{} can't send now, tx buffer is full", self.handle);
                socket.register_send_waker(&waker);
            }
            PollState {
                readable,
                writable,
                hangup: self.hung_up(),
            }
        });
        if write && !ready.writable && !self.loopback.watch_writer(waker) {
            ready.writable = true;
        }
        ready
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

    async fn send_when_ready<F, R>(&self, blocking: bool, waker: &core::task::Waker,
        mut send: F) -> SockResult<R>
    where
        F: FnMut() -> SockResult<R>,
    {
        if !blocking {
            return send();
        }
        loop {
            let timestamp = SOCKET_SET.poll_interfaces();
            let result = send();
            SOCKET_SET.check_poll(timestamp);
            match result {
                Err(SysError::EAGAIN) => {
                    if !self.loopback.watch_writer(waker) { return Err(SysError::EPIPE); }
                    wait_for_socket().await?;
                }
                other => return other,
            }
        }
    }
}

async fn wait_for_socket() -> SockResult<()> {
    // A signal arriving before the caller published Interruptable set
    // signal_work but left no wakeup. Check it before actually sleeping.
    check_socket_signal()?;
    suspend_now().await;
    check_socket_signal()
}

#[inline]
pub(crate) fn check_socket_signal() -> SockResult<()> {
    let task = current_task().unwrap();
    if task.signal_work.load(Ordering::Acquire)
        // A sender can close and exit before the receiver runs. Default
        // SIGCHLD may wake it, but cannot interrupt the pending receive.
        && task.with_sig_manager(|manager| {
            manager.check_pending_flag(!(manager.blocked_sigs | manager.ignored_sets()))
        })
    {
        return Err(SysError::EINTR);
    }
    Ok(())
}

impl Drop for UdpSocket {
    fn drop(&mut self) {
        log::debug!("[UdpSocket::drop] handle {} dropped", self.handle);
        if let Some(endpoint) = self.local_endpoint.read().as_ref() {
            udp_loopback::unregister(&self.loopback, endpoint.port);
        }
        self.loopback.close();
        SOCKET_SET.with_socket_mut::<udp::Socket, _, _>(self.handle, |socket| socket.close());
        SOCKET_SET.remove(self.handle);
    }
}
