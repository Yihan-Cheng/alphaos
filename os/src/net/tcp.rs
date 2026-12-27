// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
use core::{fmt::UpperExp, future::Future, net::SocketAddr, sync::atomic::{AtomicBool, AtomicU8, Ordering}, time::{self}};

use crate::{ net::addr::LOCAL_IPV4, sync::{mutex::SpinNoIrqLock, UPSafeCell}, syscall::{sys_error::SysError, SysResult}, task::current_task, timer::{ffi::TimeVal, get_current_time, timed_task::ksleep}, utils::{get_waker, suspend_now, yield_now, Select2Futures, SelectOutput}};

use super::{addr::{ ZERO_IPV4_ADDR, ZERO_IPV4_ENDPOINT}, get_ephemeral_port, listen_table::{AcceptConn, ListenTable}, socket::{PollState, Sock}, tcp_loopback::LoopbackEnd, NetPollTimer, SocketSetWrapper, ETH0, LISTEN_TABLE, PORT_END, PORT_START, RCV_SHUTDOWN, SEND_SHUTDOWN, SHUTDOWN_MASK, SHUTRD, SHUTRDWR, SHUTWR, SOCKET_SET, SOCK_RAND_SEED};
use alloc::vec::Vec;
use fatfs::warn;
use hal::println;
use smoltcp::{
    iface::{SocketHandle, SocketSet},
    socket::tcp::{self, ConnectError, State},
    wire::{IpAddress, IpEndpoint, IpListenEndpoint},
};
use spin::Spin;
use super::socket::SockResult;
use rand::{Rng, SeedableRng};
use rand::rngs::SmallRng;
use rand::RngCore;
use log::info;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SocketState {
    /// Socket is not working
    Closed = 0,
    /// Socket is waiting for connection
    Busy = 1,
    /// Socket is connecting(for user socket)
    Connecting = 2,
    /// Socket is connected(for user socket)
    Connected = 3,
    /// Socket is listening(for server socket)
    Listening = 4,
}

impl From<u8> for SocketState {
    fn from(value: u8) -> Self {
        match value {
            0 => SocketState::Closed,
            1 => SocketState::Busy,
            2 => SocketState::Connecting,
            3 => SocketState::Connected,
            4 => SocketState::Listening,
            _ => panic!("Invalid SocketState value"),
        }
    }
}
/// TCP Socket
pub struct TcpSocket {
    /// socket state
    state: AtomicU8,
    /// socket handle
    handle: UPSafeCell<Option<SocketHandle>>,
    /// in-kernel loopback stream fast-path
    loopback: UPSafeCell<Option<LoopbackEnd>>,
    /// local endpoint
    local_endpoint: UPSafeCell<Option<IpEndpoint>>,
    /// remote endpoint
    remote_endpoint: UPSafeCell<Option<IpEndpoint>>,
    /// whether in non=blokcing mode
    nonblock_flag: AtomicBool,
    /// A connected stream delivers a reset error once, then EOF.
    reset_reported: AtomicBool,
    /// shutdown flag
    shutdown_flag: UPSafeCell<u8>,
    /// reuse addr flag
    reuse_addr_flag: AtomicBool,
    // The common untimed path avoids disabling interrupts to examine None.
    timeout_enabled: AtomicBool,
    timeout: SpinNoIrqLock<Option<TimeVal>>,
}

unsafe impl Send for TcpSocket {}
unsafe impl Sync for TcpSocket {}

impl TcpSocket {
    /// new a TcpSocket without a socket handle (Still not get in the SocketSet)
    pub const fn new_v4_without_handle() -> Self {
        Self {
            state: AtomicU8::new(SocketState::Closed as u8),
            handle: UPSafeCell::const_new(None),
            loopback: UPSafeCell::const_new(None),
            local_endpoint: UPSafeCell::const_new(Some(ZERO_IPV4_ENDPOINT)),
            remote_endpoint: UPSafeCell::const_new(Some(ZERO_IPV4_ENDPOINT)),
            nonblock_flag: AtomicBool::new(false),
            reset_reported: AtomicBool::new(false),
            shutdown_flag: UPSafeCell::const_new(0),
            reuse_addr_flag: AtomicBool::new(false),
            timeout_enabled: AtomicBool::new(false),
            timeout: SpinNoIrqLock::new(None),
        }
    }
    /// create a TcpSocket with a socket handle
    pub const fn new_v4_connected(handle: SocketHandle, local_endpoint: IpEndpoint, remote_endpoint: IpEndpoint) -> Self {
        Self {
            state: AtomicU8::new(SocketState::Connected as u8),
            handle: UPSafeCell::const_new(Some(handle)),
            loopback: UPSafeCell::const_new(None),
            local_endpoint: UPSafeCell::const_new(Some(local_endpoint)),
            remote_endpoint: UPSafeCell::const_new(Some(remote_endpoint)),
            nonblock_flag: AtomicBool::new(false),
            reset_reported: AtomicBool::new(false),
            shutdown_flag: UPSafeCell::const_new(0),
            reuse_addr_flag: AtomicBool::new(false),
            timeout_enabled: AtomicBool::new(false),
            timeout: SpinNoIrqLock::new(None),
        }
    }
    /// create a connected in-kernel loopback TcpSocket
    pub const fn new_v4_loopback(end: LoopbackEnd, local_endpoint: IpEndpoint, remote_endpoint: IpEndpoint) -> Self {
        Self {
            state: AtomicU8::new(SocketState::Connected as u8),
            handle: UPSafeCell::const_new(None),
            loopback: UPSafeCell::const_new(Some(end)),
            local_endpoint: UPSafeCell::const_new(Some(local_endpoint)),
            remote_endpoint: UPSafeCell::const_new(Some(remote_endpoint)),
            nonblock_flag: AtomicBool::new(false),
            reset_reported: AtomicBool::new(false),
            shutdown_flag: UPSafeCell::const_new(0),
            reuse_addr_flag: AtomicBool::new(false),
            timeout_enabled: AtomicBool::new(false),
            timeout: SpinNoIrqLock::new(None),
        }
    }
    #[inline]
    pub fn is_loopback(&self) -> bool {
        self.loopback_ref().is_some()
    }

    #[cfg(not(feature = "smp"))]
    pub(crate) unsafe fn resident_bytes(&self, ptr: usize, len: usize, send: bool) -> Option<usize> {
        if self.state() != SocketState::Connected || self.get_shutdown() != 0
            || self.timeout_enabled.load(Ordering::Acquire) { return None; }
        unsafe { self.loopback_ref()?.resident_bytes(ptr, len, send) }
    }

    #[cfg(not(feature = "smp"))]
    pub(crate) fn try_stream_pages(
        &self, vm: &mut crate::mm::UserVmSpace, addr: usize, len: usize, send: bool,
    ) -> Option<usize> {
        if self.state() != SocketState::Connected || self.get_shutdown() != 0
            || self.get_timeout().is_some() { return None; }
        self.loopback_ref()?.transfer_pages(vm, addr, len, send)
    }

    #[inline]
    pub fn poll_loopback_read(
        &self,
        cx: &mut core::task::Context<'_>,
        buf: &mut [u8],
    ) -> core::task::Poll<Result<usize, SysError>> {
        let shutdown = self.get_shutdown();
        if shutdown & RCV_SHUTDOWN != 0 {
            return core::task::Poll::Ready(Ok(0));
        }
        if self.state() != SocketState::Connected && shutdown == 0 {
            return core::task::Poll::Ready(Err(SysError::ENOTCONN));
        }
        let lb = self.loopback_ref().unwrap();
        let nonblock = self.nonblock();
        match lb.try_recv(buf, (!nonblock).then_some(cx.waker())) {
            Ok(n) => core::task::Poll::Ready(Ok(n)),
            Err(SysError::EAGAIN) if nonblock => core::task::Poll::Ready(Err(SysError::EAGAIN)),
            Err(SysError::EAGAIN) => core::task::Poll::Pending,
            Err(e) => core::task::Poll::Ready(Err(e)),
        }
    }

    #[inline]
    pub fn poll_loopback_write(
        &self,
        cx: &mut core::task::Context<'_>,
        buf: &[u8],
    ) -> core::task::Poll<Result<usize, SysError>> {
        let shutdown = self.get_shutdown();
        if shutdown & SEND_SHUTDOWN != 0 {
            return core::task::Poll::Ready(Err(SysError::EPIPE));
        }
        if self.state() != SocketState::Connected && shutdown == 0 {
            return core::task::Poll::Ready(Err(SysError::ENOTCONN));
        }
        let lb = self.loopback_ref().unwrap();
        let nonblock = self.nonblock();
        match lb.try_send(buf, (!nonblock).then_some(cx.waker()), !nonblock) {
            Ok(n) => core::task::Poll::Ready(Ok(n)),
            Err(SysError::EAGAIN) if nonblock => core::task::Poll::Ready(Err(SysError::EAGAIN)),
            Err(SysError::EAGAIN) => core::task::Poll::Pending,
            Err(e) => core::task::Poll::Ready(Err(e)),
        }
    }
    #[inline]
    fn loopback_ref(&self) -> Option<&LoopbackEnd> {
        unsafe { (*self.loopback.get()).as_ref() }
    }
    #[inline]
    fn set_loopback(&self, end: LoopbackEnd) {
        unsafe {
            *self.loopback.get() = Some(end);
        }
    }
    /// get the socket state
    #[inline]
    pub fn state(&self) -> SocketState {
        self.state.load(Ordering::Acquire).into()
    }
    /// set the socket state
    pub fn set_state(&self, state: u8) {
        self.state.store(state, Ordering::SeqCst)
    }
    pub fn update_state<F, T>(&self, expect_state: SocketState, new_state: SocketState, f: F) -> Result<SockResult<T>, u8>
    where 
        F: FnOnce() -> SockResult<T>,
    {
        match self.state
        .compare_exchange(expect_state as u8, SocketState::Busy as u8, Ordering::Acquire, Ordering::Acquire)
        {
            Ok(_) => {
                let res = f();
                if res.is_ok() {
                    self.set_state(new_state as u8);
                }else {
                    self.set_state(expect_state as u8);
                }
                Ok(res)
            }
            Err(actual_state) => {Err(actual_state as u8)}
        }
    }
    /// get the socket handle mut ref
    pub fn mut_handle(&self) -> Option<&mut SocketHandle> {
        self.handle.exclusive_access().as_mut()
    }
    /// get the socket handle ref
    pub fn handle(&self) -> Option<SocketHandle> {
        unsafe{
            self.handle.get().read()
        }
    }
    /// set the socket handle
    pub fn set_handle(&self, handle: SocketHandle) {
        unsafe {
            self.handle.get().write(Some(handle));
        }
    }
    /// get the local endpoint ref
    pub fn local_endpoint(&self) -> Option<IpEndpoint> {
        unsafe{
            self.local_endpoint.get().read()
        }
    }
    /// set the local endpoint
    pub fn set_local_endpoint(&self, endpoint: IpEndpoint) {
        unsafe{
            self.local_endpoint.get().write(Some(endpoint));
        }
    }
    pub fn set_local_endpoint_with_port(&self, port: u16) {
        let inner_endpoint = self.local_endpoint.exclusive_access().clone().unwrap();
        let addr = inner_endpoint.addr;
        unsafe {
            self.local_endpoint.get().write(Some(IpEndpoint::new(addr, port)));
        }
    }
    /// get the remote endpoint ref
    pub fn remote_endpoint(&self) -> Option<IpEndpoint> {
        unsafe {
            self.remote_endpoint.get().read()
        }
    }
    /// set the remote endpoint
    pub fn set_remote_endpoint(&self, endpoint: IpEndpoint) {
        unsafe{
            self.remote_endpoint.get().write(Some(endpoint));
        }
    }
    /// set non-blocking mode
    pub fn set_nonblock(&self, nonblock: bool) {
        self.nonblock_flag.store(nonblock, Ordering::SeqCst)
    }
    /// get non-blocking mode
    #[inline]
    pub fn nonblock(&self) -> bool {
        self.nonblock_flag.load(Ordering::Acquire)
    }
    /// get shutdown flag
    #[inline]
    pub fn get_shutdown(&self) -> u8 {
        *self.shutdown_flag.get_ref()
    }
    /// set shutdown flag
    pub fn set_shutdown(&self, flag: u8) {
        unsafe {
            self.shutdown_flag.get().write(flag)
        }
    }
    /// get reuse_addr_flag
    pub fn get_reuse_addr(&self) -> bool {
        self.reuse_addr_flag.load(Ordering::Acquire)
    }

    /// set reuse_addr_flag
    pub fn set_reuse_addr(&self, reuse_flag: bool) {
        self.reuse_addr_flag.store(reuse_flag, Ordering::Release)
    }

    /// get timeout
    #[inline]
    pub fn get_timeout(&self) -> Option<TimeVal> {
        if !self.timeout_enabled.load(Ordering::Acquire) { return None; }
        *self.timeout.lock()
    }
    /// set timeout
    pub fn set_timeout(&self, timeout: Option<TimeVal>) {
        let mut value = self.timeout.lock();
        *value = timeout;
        // Publish while holding the writer lock so racing setters cannot
        // leave the fast path out of sync with the stored value.
        self.timeout_enabled.store(value.is_some(), Ordering::Release);
    }
}

impl TcpSocket {
    pub async fn connect(&self, addr: IpEndpoint) ->SockResult<()>{
        // On a miss, let a runnable local server finish bind/listen. Retry
        // the local queue after the normal pre-connect scheduling point.
        // Never hold a socket or listener lock across the yield.
        let mut yielded = false;
        let mut waited = false;
        while addr.addr == LOCAL_IPV4 && !super::raw::observes_tcp() {
            let fast = self.update_state(SocketState::Closed, SocketState::Connected, || {
                if LISTEN_TABLE.can_listen(addr.port) {
                    return Err(SysError::EAGAIN);
                }
                let robust = self.robost_port_endpoint()?;
                let local = IpEndpoint::new(LOCAL_IPV4, robust.port);
                if let Some(client_end) = LISTEN_TABLE.connect_loopback(local, addr) {
                    self.set_local_endpoint(local);
                    self.set_remote_endpoint(addr);
                    self.set_loopback(client_end);
                    Ok(())
                } else {
                    Err(SysError::EAGAIN)
                }
            });
            match fast {
                Ok(Ok(())) => return Ok(()),
                Err(_) => return Err(SysError::EEXIST),
                Ok(Err(SysError::EAGAIN)) if !yielded => {
                    yield_now().await;
                    yielded = true;
                }
                Ok(Err(SysError::EAGAIN)) if !waited && !self.nonblock()
                    && LISTEN_TABLE.can_listen(addr.port) => {
                    // A just-forked peer may itself be waiting on a timer
                    // or I/O. A yield alone cannot wake it. Allow one
                    // bounded retry only for an absent loopback listener.
                    // Never wait on a full queue or allocate an ephemeral
                    // port while the destination is absent.
                    // Wake immediately on listen. Also bound closed-port
                    // latency when the prospective server never appears.
                    let limit = time::Duration::from_millis(16);
                    let delay = self.get_timeout().filter(|t| !t.is_zero())
                        .map_or(limit, |t| limit.min(t.into()));
                    LISTEN_TABLE.wait_for_listener(addr.port, delay).await;
                    waited = true;
                }
                Ok(Err(SysError::EAGAIN)) => break,
                Ok(Err(e)) => return Err(e),
            }
        }
        if !yielded { yield_now().await; }
        // now change the state to connecting , wait for poll connect event
        self.update_state(SocketState::Closed, SocketState::Connecting, ||{
            let handle = self.handle().unwrap_or_else(|| SOCKET_SET.add_socket(SocketSetWrapper::new_tcp_socket(addr.addr)));
            let robust_endpoint = self.robost_port_endpoint()?;
            let (local_endpoint, remote_endpoint) = SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket|{
                socket.connect(ETH0.get().unwrap().iface.lock().context(),addr,robust_endpoint)
                .or_else(|e| match e {
                    ConnectError::InvalidState => {
                        log::debug!("[TcpSocket::connect] failed: InvalidState");
                        Err(SysError::EBADF)
                    }
                    ConnectError::Unaddressable => {
                        log::debug!("[TcpSocket::connect] failed: Unaddressable");
                        Err(SysError::EADDRNOTAVAIL)
                    }
                })?;
                Ok((socket.local_endpoint(), socket.remote_endpoint()))
            })?;
            self.set_local_endpoint(local_endpoint.unwrap());
            self.set_remote_endpoint(remote_endpoint.unwrap());
            self.set_handle(handle);
            // log::info!("[TCP CONNCECT], local_endpoint_port: {}, remote_endpoint_port:{}", self.local_endpoint().port,self.remote_endpoint().port);
            Ok(())
        }).unwrap_or_else(|_|{
            log::debug!("[TcpSocket::connect] failed to connect for alreay connected socket");
            Err(SysError::EEXIST)
        })?;
        
        // up to now the state is connecting, wait for poll connect event
        if self.nonblock() {
            Err(SysError::EINPROGRESS)
        }else {
            self.block_on_future(|| async {
                let connection_info = self.poll_connect().await;
                if !connection_info {
                    log::debug!("[TcpSocket::connect] try agian");
                    Err(SysError::EAGAIN)
                }else if self.state() == SocketState::Connected {
                    Ok(())
                }else {
                    log::debug!("[TcpSocket::connect] connection refused");
                    Err(SysError::ECONNREFUSED)
                }
            }).await
        }
    }
    
    pub fn bind(&self, mut new_endpoint: IpEndpoint) -> SockResult<()>  {
        // log::info!("[TcpSocket::bind] start to bind");
        self.update_state(SocketState::Closed, SocketState::Closed,||{
            // info!("new end point port {}", new_endpoint.port);
            if new_endpoint.port == 0 {
                let port = get_ephemeral_port()?;
                new_endpoint.port = port;
                // info!("[TcpSocket::bind] local port is 0, use port {}",port);
            }
            let old = unsafe {
                self.local_endpoint.get().read().unwrap()
            };
            if old != ZERO_IPV4_ENDPOINT {
                // already bind
                return Err(SysError::EINVAL); 
            }
            if let IpAddress::Ipv6(v6) = new_endpoint.addr {
                if v6.is_unspecified() {
                    // change unspecified v6 address to v4 address
                    new_endpoint.addr = ZERO_IPV4_ADDR;
                }
            }  
            self.set_local_endpoint(new_endpoint);
            // info!("now self local endpoint port {}",unsafe {
            //     self.local_endpoint.get().read().unwrap().port
            // });
            Ok(())
        })
        .unwrap_or_else(|_|{
            log::debug!("[TcpSocket::bind] failed to bind");
            Err(SysError::EINVAL)
        })
    }
    
    pub fn listen(&self) -> SockResult<()> {
        let waker = current_task().unwrap().waker_ref().as_ref().unwrap();
        self.update_state(SocketState::Closed, SocketState::Listening, ||{
            let inner_endpoint = self.robost_port_endpoint()?;
            self.set_local_endpoint_with_port(inner_endpoint.port);
            LISTEN_TABLE.listen(inner_endpoint, waker)?;
            // info!("[TcpSocket::listen] listening on endpoint which addr is {}, port is {}", inner_endpoint.addr.unwrap(),inner_endpoint.port);
            Ok(())
        }).unwrap_or_else(|_| {
            Ok(())
        })
    }
    
    
    pub fn peer_addr(&self) -> SockResult<IpEndpoint> {
        match self.state() {
            SocketState::Connected | SocketState::Listening => {
                let remote_endpoint = self.remote_endpoint().unwrap();
                Ok(remote_endpoint)
            }
            _ => Err(SysError::ENOTCONN),
        }
    }
    
    pub fn local_addr(&self) -> SockResult<IpEndpoint> {
        match self.state() {
            SocketState::Connected | SocketState::Listening | SocketState::Closed => {
                let local_endpoint = self.local_endpoint().unwrap();
                Ok(local_endpoint)
            }
            _ => Err(SysError::ENOTCONN),
        }
    }
    
    pub async fn send(&self, data: &[u8], _remote_addr: Option<IpEndpoint>) -> SockResult<usize> {
        let shutdown = self.get_shutdown();
        if shutdown & SEND_SHUTDOWN != 0 {
            if self.is_loopback() { return Err(SysError::EPIPE); }
            return Ok(0);
        }
        if self.state() == SocketState::Connecting {
            return Err(SysError::EAGAIN);
        }else if self.state() != SocketState::Connected && shutdown == 0 {
            return Err(SysError::ENOTCONN);
        }else if let Some(lb) = self.loopback_ref() {
            match lb.try_send(data, None, !self.nonblock()) {
                Ok(n) => return Ok(n),
                Err(SysError::EAGAIN) if self.nonblock() => return Err(SysError::EAGAIN),
                Err(SysError::EAGAIN) => {}
                Err(e) => return Err(e),
            }
            let waker = get_waker().await;
            loop {
                match lb.try_send(data, Some(&waker), true) {
                    Ok(n) => return Ok(n),
                    Err(SysError::EAGAIN) => {
                        suspend_now().await;
                        let task = current_task().unwrap();
                        let has_signal_flag = task.with_sig_manager(|sig_manager| {
                            let block_sig = sig_manager.blocked_sigs;
                            sig_manager.check_pending_flag(!block_sig)
                        });
                        if has_signal_flag {
                            return Err(SysError::EINTR);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }else {
            let handle = self.handle().unwrap();
            let waker = get_waker().await;
            let ret = self.block_on(|| {
                SOCKET_SET.with_socket_mut::<tcp::Socket,_,_>( handle, |socket| {
                    if !socket.is_active() || !socket.may_send() {
                        return Err(SysError::ECONNRESET);
                    }else if socket.can_send() {
                        let len = socket.send_slice(data).map_err(|_| {
                            log::debug!("send error beacuse of EBADF");
                            SysError::EBADF
                        })?;
                        Ok(len)
                    }else {
                         // tx buffer is full
                        log::debug!("[TcpSocket::send] handle{handle} send buffer is full, register waker and suspend");
                        socket.register_send_waker(&waker);
                        Err(SysError::EAGAIN)
                    }
                })
            }).await;
            // Let the socket's send window and waker handle backpressure.
            let timestamp = SOCKET_SET.poll_interfaces();
            SOCKET_SET.check_poll(timestamp);
            ret
        }
    }
    
    #[inline]
    pub fn try_loopback_send(&self, data: &[u8], dontwait: bool) -> Option<SockResult<usize>> {
        let lb = self.loopback_ref()?;
        let shutdown = self.get_shutdown();
        if shutdown & SEND_SHUTDOWN != 0 {
            return Some(Err(SysError::EPIPE));
        }
        let state = self.state();
        if state == SocketState::Connecting {
            return Some(Err(SysError::EAGAIN));
        }
        if state != SocketState::Connected && shutdown == 0 {
            return Some(Err(SysError::ENOTCONN));
        }
        Some(lb.try_send(data, None, !dontwait && !self.nonblock()))
    }

    #[inline]
    pub fn try_loopback_recv(&self, data: &mut [u8]) -> Option<SockResult<(usize, IpEndpoint)>> {
        let lb = self.loopback_ref()?;
        let peer_addr = match self.peer_addr() {
            Ok(a) => a,
            Err(e) => return Some(Err(e)),
        };
        Some(lb.try_recv(data, None).map(|n| (n, peer_addr)))
    }

    // One state check for recv() without a peer-address result. A
    // blocking reader may register under the same lock as the length
    // check. A timeout still uses the regular timed receive future.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn local_read_length(&self, waker: Option<&core::task::Waker>) -> SockResult<usize> {
        if self.get_shutdown() & RCV_SHUTDOWN != 0 { return Ok(0); }
        if self.state() != SocketState::Connected { return Err(SysError::ENOTCONN); }
        self.loopback_ref().ok_or(SysError::ENOTCONN)?.check_readable(waker)
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn local_read_bytes(&self, dst: &mut [u8]) -> SockResult<usize> {
        self.loopback_ref().ok_or(SysError::ENOTCONN)?.try_recv(dst, None)
    }

    #[inline]
    pub fn poll_loopback_readable(&self) -> Option<SockResult<(usize, IpEndpoint)>> {
        let lb = self.loopback_ref()?;
        let shutdown = self.get_shutdown();
        if shutdown & RCV_SHUTDOWN != 0 {
            return Some(self.remote_endpoint().ok_or(SysError::ENOTCONN).map(|peer| (0, peer)));
        }
        let state = self.state();
        if state == SocketState::Connecting {
            return Some(Err(SysError::EAGAIN));
        }
        if state != SocketState::Connected && shutdown == 0 {
            return Some(Err(SysError::ENOTCONN));
        }
        let peer_addr = match self.peer_addr() {
            Ok(a) => a,
            Err(e) => return Some(Err(e)),
        };
        match lb.check_readable(None) {
            Ok(avail) => Some(Ok((avail, peer_addr))),
            Err(SysError::EAGAIN) if self.nonblock() => Some(Err(SysError::EAGAIN)),
            Err(SysError::EAGAIN) => None,
            Err(e) => Some(Err(e)),
        }
    }

    /// Wait until a loopback TCP socket has data (`Ok((avail > 0, peer))`) or EOF (`Ok((0, peer))`),
    /// without requiring any intermediate kernel buffer.
    pub async fn wait_loopback_readable(&self) -> Option<SockResult<(usize, IpEndpoint)>> {
        let lb = self.loopback_ref()?;
        let shutdown = self.get_shutdown();
        if shutdown & RCV_SHUTDOWN != 0 {
            return Some(self.remote_endpoint().ok_or(SysError::ENOTCONN).map(|peer| (0, peer)));
        }
        let state = self.state();
        if state == SocketState::Connecting {
            return Some(Err(SysError::EAGAIN));
        }
        if state != SocketState::Connected && shutdown == 0 {
            return Some(Err(SysError::ENOTCONN));
        }
        let peer_addr = match self.peer_addr() {
            Ok(a) => a,
            Err(e) => return Some(Err(e)),
        };
        match lb.check_readable(None) {
            Ok(avail) => return Some(Ok((avail, peer_addr))),
            Err(SysError::EAGAIN) if self.nonblock() => return Some(Err(SysError::EAGAIN)),
            Err(SysError::EAGAIN) => {}
            Err(e) => return Some(Err(e)),
        }
        let wait = async {
            let waker = get_waker().await;
            loop {
                match lb.check_readable(Some(&waker)) {
                    Ok(avail) => return Ok((avail, peer_addr)),
                    Err(SysError::EAGAIN) => {
                        suspend_now().await;
                        let task = current_task().unwrap();
                        let has_signal_flag = task.with_sig_manager(|sig_manager| {
                            let block_sig = sig_manager.blocked_sigs;
                            sig_manager.check_pending_flag(!block_sig)
                        });
                        if has_signal_flag {
                            return Err(SysError::EINTR);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        if let Some(timeout) = self.get_timeout().filter(|_| !self.nonblock()) {
            Some(match Select2Futures::new(wait, ksleep(timeout.into())).await {
                SelectOutput::Output1(result) => result,
                SelectOutput::Output2(()) => Err(SysError::EAGAIN),
            })
        } else {
            Some(wait.await)
        }
    }

    pub async fn recv(&self, data: &mut [u8]) -> SockResult<(usize, IpEndpoint)> {
        let shutdown = self.get_shutdown();
        if shutdown & RCV_SHUTDOWN != 0 {
            log::debug!("[tcp socket] shutdown&RCV_SHUTDOWN != 0, return 0");
            let peer_addr = self.peer_addr()?;
            return Ok((0, peer_addr));
        }
        if self.state() == SocketState::Connecting {
            return Err(SysError::EAGAIN);
        }
        else if self.state() != SocketState::Connected && shutdown == 0 {
            return Err(SysError::ENOTCONN);
        }
        else if let Some(lb) = self.loopback_ref() {
            let peer_addr = self.peer_addr()?;
            match lb.try_recv(data, None) {
                Ok(n) => return Ok((n, peer_addr)),
                Err(SysError::EAGAIN) if self.nonblock() => return Err(SysError::EAGAIN),
                Err(SysError::EAGAIN) => {}
                Err(e) => return Err(e),
            }
            let receive = async {
                let waker = get_waker().await;
                loop {
                    match lb.try_recv(data, Some(&waker)) {
                        Ok(n) => return Ok((n, peer_addr)),
                        Err(SysError::EAGAIN) => {
                            suspend_now().await;
                            let task = current_task().unwrap();
                            let has_signal_flag = task.with_sig_manager(|sig_manager| {
                                let block_sig = sig_manager.blocked_sigs;
                                sig_manager.check_pending_flag(!block_sig)
                            });
                            if has_signal_flag {
                                return Err(SysError::EINTR);
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
            };
            if let Some(timeout) = self.get_timeout().filter(|_| !self.nonblock()) {
                match Select2Futures::new(receive, ksleep(timeout.into())).await {
                    SelectOutput::Output1(result) => result,
                    SelectOutput::Output2(()) => Err(SysError::EAGAIN),
                }
            } else {
                receive.await
            }
        }
        else {
            let peer_addr = self.peer_addr()?;
            let handle = self.handle().unwrap();
            let waker = get_waker().await;
            let receive = self.block_on(|| {
                SOCKET_SET.with_socket_mut::<tcp::Socket,_,_>(handle, |socket|{
                    match socket.recv_slice(data) {
                        Ok(0) if !data.is_empty() => {
                            socket.register_recv_waker(&waker);
                            Err(SysError::EAGAIN)
                        }
                        Ok(bytes) => Ok((bytes, peer_addr)),
                        Err(tcp::RecvError::Finished) => Ok((0, peer_addr)),
                        Err(tcp::RecvError::InvalidState) => {
                            if self.reset_reported.swap(true, Ordering::Relaxed) {
                                Ok((0, peer_addr))
                            } else {
                                Err(SysError::ECONNRESET)
                            }
                        }
                    }
                })
            });
            let result = if let Some(timeout) = self.get_timeout().filter(|_| !self.nonblock()) {
                match Select2Futures::new(receive, ksleep(timeout.into())).await {
                    SelectOutput::Output1(result) => result,
                    SelectOutput::Output2(()) => Err(SysError::EAGAIN),
                }
            } else {
                receive.await
            };
            if self.nonblock() && matches!(result, Ok((bytes, _)) if bytes > 0) {
                // Reading frees receive-window space and can unblock the peer.
                let timestamp = SOCKET_SET.poll_interfaces();
                SOCKET_SET.check_poll(timestamp);
            }
            result
        }
        
    }

    pub fn shutdown(&self, how: u8) -> SockResult<()> {
        let mut shutdown = self.get_shutdown();
        match how {
            SHUTRD => shutdown |= RCV_SHUTDOWN,
            SHUTWR => shutdown |= SEND_SHUTDOWN,
            SHUTRDWR => shutdown |= SHUTDOWN_MASK,
            _ => return Err(SysError::EINVAL),
        }
        self.set_shutdown(shutdown);
        if let Some(lb) = self.loopback_ref() {
            lb.shutdown(shutdown);
            if shutdown == SHUTDOWN_MASK {
                self.set_state(SocketState::Closed as u8);
            }
            return Ok(());
        }
        // for stream socket
        self.update_state(SocketState::Connected, SocketState::Closed, ||  {
            let handle = self.handle().unwrap();
            SOCKET_SET.with_socket_mut::<tcp::Socket, _, _,>(handle, |socket| {
                // info!("tcp socket shutdown, before state is {}", socket.state());
                socket.close();
                // info!("tcp socket shutdown, after state is {}" , socket.state());
            });
            let time_instance = SOCKET_SET.poll_interfaces();
            SOCKET_SET.check_poll(time_instance);
            Ok(())
        }).unwrap_or(Ok(()))?;
        // for listener socket
        self.update_state(SocketState::Listening, SocketState::Closed, ||{
            let local_port = self.local_endpoint().unwrap().port;
            self.set_local_endpoint(ZERO_IPV4_ENDPOINT);
            LISTEN_TABLE.unlisten(local_port);
            let time_instance = SOCKET_SET.poll_interfaces();
            SOCKET_SET.check_poll(time_instance);
            Ok(())
        }).unwrap_or(Ok(()))?;
        Ok(()) 
    }
    pub async fn poll(&self) -> PollState {
        match self.state() {
            SocketState::Connecting => {
                let writable = self.poll_connect().await;
                PollState {
                    readable: false,
                    writable: writable,
                    hangup: false,
                }
            },
            SocketState::Closed => {
                let hangup = self.poll_closed();
                PollState {
                    readable: false,
                    writable: false,
                    hangup: hangup,
                }
            },
            SocketState::Busy => PollState { readable: false, writable: false, hangup: false },
            SocketState::Connected => self.poll_stream().await,
            SocketState::Listening => {
                let readable = self.poll_listener().await;
                PollState {
                    readable,
                    writable: false,
                    hangup: false,
                }
            },
        }
    }
}

impl TcpSocket {
    /// read current endpoint and make it robust if it lack port or anything else
    fn  robost_port_endpoint(&self) -> SockResult<IpListenEndpoint> {
        let local_endpoint = self.local_endpoint().unwrap();
        let port = if local_endpoint.port == 0 {
            // info!("get a random port");
            get_ephemeral_port()?
        }else {
            local_endpoint.port
        };
        // info!("[robost_port_endpoint] now port is {} ",port);
        let addr = if local_endpoint.addr.is_unspecified() {
            // log::warn!("[robost_port_endpoint] local endpoint addr is unspecified, use ipv4 local addr");
            // Some(LOCAL_IPV4)
            None
        }else {
            Some(local_endpoint.addr)
        };
        // log::info!("[robost_port_endpoint] addr is {:?}, port is {}", addr, port);
        Ok(IpListenEndpoint {
            addr,
            port,
        })
    }
    /// block_on a future and wait for poll_connect to check its connection state
    async fn block_on_future<F, T, Future> (&self, mut f: F) -> SockResult<T>
    where 
        F: FnMut() -> Future,
        Future: core::future::Future<Output = SockResult<T>>,
        {
            // log::info!("in block on future");
            if self.nonblock() {
                f().await
            }else {
                loop {
                    let time_instance = SOCKET_SET.poll_interfaces();
                    let ret = f().await;
                    SOCKET_SET.check_poll(time_instance);
                    match ret {
                        Ok(res) => {
                            return Ok(res);
                        }
                        Err(SysError::EAGAIN) => {
                            log::debug!("[block_on_future] ret state:EAGAIN!");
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
                        Err(e) => {
                            return Err(e);
                    }
                }
            }
        }
    }
    async fn block_on<F, T>(&self, mut f: F) -> SockResult<T>
    where 
        F: FnMut() -> SockResult<T>,
    {
        if self.nonblock() {
            f()
        }else {
            loop {
                let time_instance = SOCKET_SET.poll_interfaces();
                let ret = f();
                SOCKET_SET.check_poll(time_instance);
                match ret {
                    Ok(res) => {
                        return Ok(res);
                    }
                    Err(SysError::EAGAIN) => {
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
                    Err(e) => {
                        return Err(e);
                    }
                }
            }
        }
    }
    /// poll the tcp connect event and return true if the socket is connected
    async fn poll_connect(&self) -> bool {
        let handle = unsafe{self.handle.get().read()}.unwrap();
        let waker = get_waker().await;
        SOCKET_SET.with_socket_mut::<tcp::Socket,_,_>(handle, |socket|{
            match socket.state() {
                State::SynSent => {
                    // this means the request is sent, but not yet received by the remote endpoint
                    log::debug!("[TcpSocket::poll_concect]:the request is sent, but not yet received by the remote endpoint ");
                    socket.register_recv_waker(&waker);
                    false
                }
                State::Established => {
                    // this means the connection is established
                    self.set_state(SocketState::Connected as u8);
                    // info!("[TcpSocket::poll_concect] socket is connected");
                    true
                }
                _ => {
                    log::debug!("wrong state, back to zero state");
                    self.local_endpoint.exclusive_access().replace(ZERO_IPV4_ENDPOINT);
                    self.remote_endpoint.exclusive_access().replace(ZERO_IPV4_ENDPOINT);
                    self.set_state(SocketState::Closed as u8);
                    true
                }
            } 
        })
    }
    // A probe never sleeps. A blocking poll must recheck with its
    // own waker under the pair or listen-table lock before sleeping.
    pub(super) fn poll_local_stream(&self, waker: Option<&core::task::Waker>,
        read: bool, write: bool) -> Option<PollState> {
        match self.state() {
            SocketState::Connected => self.loopback_ref().map(|lb| lb.poll_state(waker, read, write)),
            #[cfg(not(feature = "smp"))]
            SocketState::Listening if waker.is_none() => {
                let readable = if read {
                    let port = self.local_endpoint()?.port;
                    // Wildcard listeners can also receive over the NIC.
                    // A snapshot must not displace a sleeping acceptor.
                    super::poll_interfaces();
                    LISTEN_TABLE.can_accept(port, None)
                } else {
                    false
                };
                Some(PollState { readable, writable: false, hangup: false })
            }
            _ => None,
        }
    }

    async fn poll_stream(&self) -> PollState {
        let waker = get_waker().await;
        if let Some(lb) = self.loopback_ref() {
            return lb.poll_state(Some(&waker), true, true);
        }
        let handle = unsafe {
            self.handle.get().read().unwrap()
        };
        SOCKET_SET.with_socket_mut::<tcp::Socket,_,_>(handle, |socket|{
            let readable = !socket.may_recv()  || socket.can_recv();
            let writable = !socket.may_send() || socket.can_send();
            if !readable {
                socket.register_recv_waker(&waker);
            }  
            if !writable {
                socket.register_send_waker(&waker);
            }
            PollState {
                readable,
                writable,
                hangup: false,
            }
        })
    }

    async fn poll_listener(&self) -> bool {
        let local_addr = self.local_addr().unwrap();
        let waker = get_waker().await;
        LISTEN_TABLE.can_accept(local_addr.port, Some(&waker))
    }

    fn poll_closed(&self) -> bool {
        if self.loopback_ref().is_some() {
            return true;
        }
        let handle = unsafe {
            self.handle.get().read()
        };
        if let Some(handle) = handle {
            SOCKET_SET.with_socket_mut::<tcp::Socket,_,_>(handle, |socket| {
                log::debug!(
                    "[TcpSocket::poll_closed] handle {handle} state {}",
                    socket.state()
                );
                matches!(socket.state(), State::CloseWait| State::FinWait2 | State::TimeWait)
            })
        }else {
            false
        }
    }
    /// accept method for listener socket, only for tcp socket
    pub async fn accecpt(&self) -> SockResult<TcpSocket> {
        if self.state() != SocketState::Listening {
            log::debug!("socket accept state is not listening");
            return Err(SysError::EINVAL);
        }
        let local_port = self.local_endpoint().unwrap().port;
        if let Some((end, (local_endpoint, remote_endpoint))) = LISTEN_TABLE.try_accept_loopback(local_port) {
            return Ok(TcpSocket::new_v4_loopback(end, local_endpoint, remote_endpoint));
        }
        let waker = get_waker().await;
        let blocking = !self.nonblock();
        loop {
            // A local connect publishes an already established pair.
            // After a wake the pair is immediately consumable. An external
            // SYN, spurious wake or competing accept uses the NIC path.
            let timestamp = if blocking { Some(SOCKET_SET.poll_interfaces()) } else { None };
            let pending = LISTEN_TABLE.accept(local_port, &waker);
            if let Some(t) = timestamp { SOCKET_SET.check_poll(t); }
            match pending {
                Ok(AcceptConn::Loopback(end, (local, remote))) =>
                    return Ok(TcpSocket::new_v4_loopback(end, local, remote)),
                Ok(AcceptConn::Smoltcp(handle, (local, remote))) =>
                    return Ok(TcpSocket::new_v4_connected(handle, local, remote)),
                Err(SysError::EAGAIN) if blocking => {
                    super::udp::check_socket_signal()?;
                    suspend_now().await;
                    super::udp::check_socket_signal()?;
                    if let Some((end, (local, remote))) = LISTEN_TABLE.try_accept_loopback(local_port) {
                        return Ok(TcpSocket::new_v4_loopback(end, local, remote));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for TcpSocket {
    fn drop (&mut self) {
        log::debug!("[TcpSocket::drop]");
        // LoopbackEnd::drop already shuts down both directions, even
        // for a connection still queued at its listener. There is no
        // smoltcp socket to close for an in-kernel connection.
        if !self.is_loopback() {
            self.shutdown(SHUTRDWR).ok();
        }
        if let Some(handle) = unsafe{self.handle.get().read()} {
            SOCKET_SET.remove(handle);
        }
    }
}
