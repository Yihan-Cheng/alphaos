// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
use core::{sync::atomic::{self, AtomicBool, AtomicU32, AtomicUsize, Ordering}, task::Poll};

use alloc::{boxed::Box, string::String, sync::Arc, vec::Vec};
use async_trait::async_trait;
use fatfs::info;
use smoltcp::{socket::udp, wire::{IpAddress, IpEndpoint, IpListenEndpoint, IpProtocol}};
use crate::{fs::{vfs::{file::PollEvents, inode::InodeMode, Dentry, DentryInner, File, FileInner, Inode, InodeInner}, OpenFlags}, net::{addr::ZERO_IPV4_ENDPOINT, crypto::{encode_raw, AlgInstance, AlgType, SockAddrAlg}, raw::RawSocket, socketpair::{SocketPairConnection, SocketPairInternal}, LOCAL_IPS}, sync::mutex::{SpinNoIrq, SpinNoIrqLock}, syscall::sys_error::SysError, task::current_task, timer::ffi::TimeSpec};
use crate::syscall::net::SocketType;
use super::{addr::{SockAddr, SockAddrIn4, ZERO_IPV4_ADDR}, poll_interfaces, tcp::TcpSocket, udp::UdpSocket, SaFamily, UnixSocket};
pub type SockResult<T> = Result<T, SysError>;

// run_tasks installs one stable executor waker before the first user
// trap. Keep only a weak task identity for that waker. Timed-out polls
// must not pin a dead task's executor allocation until the next packet.
// A different executor or nested future must keep its actual waker.
pub(super) enum SocketWaiter {
    User(alloc::sync::Weak<crate::task::task::TaskControlBlock>),
    Other(core::task::Waker),
}

impl SocketWaiter {
    #[inline]
    fn new(w: &core::task::Waker) -> Self {
        if let Some(task) = current_task() {
            if task.waker_ref().as_ref().is_some_and(|real| real.will_wake(w)) {
                return Self::User(Arc::downgrade(task));
            }
        }
        Self::Other(w.clone())
    }

    #[inline]
    fn live(&self) -> bool {
        match self {
            Self::User(task) => task.strong_count() != 0,
            Self::Other(_) => true,
        }
    }

    #[inline]
    fn matches(&self, w: &core::task::Waker) -> bool {
        match self {
            Self::User(old) => current_task().is_some_and(|task| {
                old.as_ptr() == Arc::as_ptr(task)
                    && task.waker_ref().as_ref().is_some_and(|real| real.will_wake(w))
            }),
            Self::Other(old) => old.will_wake(w),
        }
    }

    #[inline]
    fn wake(self) {
        match self {
            Self::User(old) => {
                if let Some(task) = old.upgrade() {
                    if let Some(w) = task.waker_ref() { w.wake_by_ref(); }
                }
            }
            Self::Other(w) => w.wake(),
        }
    }
}

// An endpoint can be shared by threads, dup and poll. Keep the usual
// single waiter inline. Only distinct concurrent waiters allocate.
#[derive(Default)]
pub(super) enum SocketWaiters {
    #[default]
    Empty,
    One(SocketWaiter),
    Many(Vec<SocketWaiter>),
}

impl SocketWaiters {
    #[inline]
    pub(super) fn register(&mut self, w: &core::task::Waker) {
        match self {
            Self::Empty => *self = Self::One(SocketWaiter::new(w)),
            Self::One(old) if old.matches(w) => {}
            _ => self.register_shared(w),
        }
    }

    #[cold]
    fn register_shared(&mut self, w: &core::task::Waker) {
        match core::mem::take(self) {
            Self::One(old) if old.live() => {
                *self = Self::Many(alloc::vec![old, SocketWaiter::new(w)]);
            }
            Self::Many(mut all) => {
                // Only prune dead task identities. A live reader may be
                // stopped or between registration and going to sleep.
                all.retain(SocketWaiter::live);
                if !all.iter().any(|old| old.matches(w)) {
                    all.push(SocketWaiter::new(w));
                }
                if all.len() == 1 {
                    *self = Self::One(all.pop().unwrap());
                } else {
                    if all.len() < all.capacity() / 4 { all.shrink_to_fit(); }
                    *self = Self::Many(all);
                }
            }
            _ => *self = Self::One(SocketWaiter::new(w)),
        }
    }

    #[inline]
    pub(super) fn take(&mut self) -> Option<Self> {
        if matches!(self, Self::Empty) { None } else { Some(core::mem::take(self)) }
    }

    #[inline]
    pub(super) fn wake(self) {
        match self {
            Self::Empty => {}
            Self::One(w) => w.wake(),
            Self::Many(all) => for w in all { w.wake(); },
        }
    }
}
/// a trait for differnt socket types
/// net poll results.
#[derive(Debug, Default, Clone, Copy)]
pub struct PollState {
    /// Object can be read now.
    pub readable: bool,
    /// Object can be writen now.
    pub writable: bool,
    /// object has been hanguped waiting for polling.
    pub hangup: bool,
}
pub enum Sock {
    TCP(TcpSocket),
    UDP(UdpSocket),
    Unix(UnixSocket),
    SocketPair(SocketPairConnection),
    Raw(RawSocket),
}
impl Sock {
    /// connect method for socket connect to remote socket, for user socket
    pub async fn connect(&self, addr: IpEndpoint) -> SockResult<()>{
        match self {
            Sock::TCP(tcp) => tcp.connect(addr).await,
            Sock::UDP(udp) => udp.connect(addr),
            Sock::Unix(_) => {Ok(())},
            _ =>  Err(SysError::EAFNOSUPPORT),
        }
    }
    /// bind method for socket to tell kernel which local address to bind to, for server socket
    pub fn bind(&self, _sock_fd: usize, local_addr: SockAddr) -> SockResult<()>{
        match self {
            Sock::TCP(tcp) => {
                // let family = unsafe {
                //     SaFamily::try_from(local_addr.family)?
                // };
                let local_addr = local_addr.into_listen_endpoint()?;
                let addr = if local_addr.addr.is_none(){
                   ZERO_IPV4_ADDR
                }else{
                    local_addr.addr.unwrap()
                };
                if !LOCAL_IPS.contains(&addr) {
                    return Err(SysError::EADDRNOTAVAIL);
                }
                tcp.bind(IpEndpoint::new(addr, local_addr.port))
            }
            Sock::UDP(udp) => udp.bind(local_addr.into_listen_endpoint()?),
            // todo: suit for most cases
            Sock::Unix(_) => Err(SysError::ENOTDIR),
            _ => {
                Err(SysError::EAFNOSUPPORT)
            }
        }
    }
    /// listen method for socket to listen for incoming connections, for server socket
    pub fn listen(&self) -> SockResult<()>{
        match self {
            Sock::TCP(tcp) => tcp.listen(),
            Sock::UDP(udp) => Err(SysError::EOPNOTSUPP),
            _ => Err(SysError::EAFNOSUPPORT),
        }
    }
    /// set socket non-blocking, 
    pub fn set_nonblocking(&self, enabled: bool) {
        match self {
            Sock::TCP(tcp) => tcp.set_nonblock(enabled),
            Sock::UDP(udp) => udp.set_nonblocking(enabled),
            _ => {},
        }
    }
    /// get the peer_addr of the socket
    pub fn peer_addr(&self) -> SockResult<SockAddr>{
        match self {
            Sock::TCP(tcp) => {
                let peer_addr = tcp.peer_addr()?;
                Ok(SockAddr::from_endpoint(peer_addr))
            },
            Sock::UDP(udp_socket) => {
                let peer_addr = udp_socket.peer_addr()?;
                Ok(SockAddr::from_endpoint(peer_addr))
            },
            _ =>  Err(SysError::EAFNOSUPPORT),
        }
    }
    /// get the local_addr of the socket
    pub fn local_addr(&self) -> SockResult<SockAddr>{
        match self {
            Sock::TCP(tcp) => {
                let local_addr = tcp.local_addr()?;
                Ok(SockAddr::from_endpoint(local_addr))
            },
            Sock::UDP(udp_socket) => {
                let local_addr = udp_socket.local_addr()?;
                Ok(SockAddr::from_endpoint(local_addr))
            },
            _ =>  Err(SysError::EAFNOSUPPORT),
        }
    }
    /// send data to the socket
    pub async fn send(&self, data: &[u8], remote_addr: Option<IpEndpoint>) -> SockResult<usize>{
        self.send_flags(data, remote_addr, false).await
    }

    pub(crate) async fn send_flags(&self, data: &[u8], remote_addr: Option<IpEndpoint>,
        dontwait: bool) -> SockResult<usize> {
        match self {
            Sock::TCP(tcp) => tcp.send(data, remote_addr).await,
            Sock::UDP(udp_socket) => {
                let peer = match remote_addr {
                    Some(addr) => addr,
                    None => udp_socket.peer_addr()?,
                };
                udp_socket.send_to_flags(data, peer, dontwait).await
            },
            Sock::Raw(raw) => raw.send(data, remote_addr).await,
            Sock::Unix(_) =>  Err(SysError::EAFNOSUPPORT),
            Sock::SocketPair(socket_pair) => socket_pair.send(data).await,
        }
    }
    /// recv data from the socket
    pub async fn recv(&self, data: &mut [u8]) -> SockResult<(usize, IpEndpoint)>{
        self.recv_flags(data, false).await
    }

    pub(crate) async fn recv_flags(&self, data: &mut [u8], dontwait: bool) -> SockResult<(usize, IpEndpoint)> {
        match self {
            Sock::TCP(tcp) => tcp.recv(data).await,
            Sock::UDP(udp_socket) => udp_socket.recv_flags(data, dontwait).await,
            Sock::Unix(_) =>  Err(SysError::EAFNOSUPPORT),
            Sock::SocketPair(pair) => {
                let res = pair.recv(data).await?;
                Ok((res, ZERO_IPV4_ENDPOINT))
            },
            Sock::Raw(raw) => raw.recv(data).await.map(|len|(len,ZERO_IPV4_ENDPOINT)),
        }
    }
    /// shutdown a connection
    pub fn shutdown(&self, how: u8) -> SockResult<()>{
        match self {
            Sock::TCP(tcp) => tcp.shutdown(how),
            Sock::UDP(udp_socket) => udp_socket.shutdown(how),
            Sock::Unix(_) =>  Err(SysError::EAFNOSUPPORT),
            Sock::SocketPair(pair) => Ok(pair.close()),
            Sock::Raw(raw) => raw.shutdown(),
        }
    }
    /// poll the socket for events
    pub async fn poll(&self) -> PollState{
        match self {
            Sock::TCP(tcp) => tcp.poll().await,
            Sock::UDP(udp_socket) => udp_socket.poll().await,
            _ => todo!(),
        }
    }
    /// for tcp socket listener, accept a connection
    pub async fn accept(&self) -> SockResult<TcpSocket> {
        match self {
            Sock::TCP(tcp) => {
                        let new  = tcp.accecpt().await?;
                        Ok(new)
                    }
            Sock::UDP(udp_socket) => Err(SysError::EOPNOTSUPP),
            _ =>  Err(SysError::EAFNOSUPPORT),
        }
    }
    /// set socket reuse addr
    pub fn set_reuse_addr(&self, reuse_flag: bool) {
        match self {
            Sock::TCP(tcp) => tcp.set_reuse_addr(reuse_flag),
            Sock::UDP(udp) => udp.set_reuse_addr(reuse_flag),
            _ => {},
        }
    }

    pub fn set_reuse_port(&self, enabled: bool) {
        if let Sock::UDP(udp) = self {
            udp.set_reuse_port(enabled);
        }
    }

    pub fn get_reuse_port(&self) -> bool {
        matches!(self, Sock::UDP(udp) if udp.get_reuse_port())
    }

    /// get_reuse_addr_flag
    pub fn get_reuse_addr_flag(&self) -> bool {
        match self {
            Sock::TCP(tcp) => tcp.get_reuse_addr(),
            Sock::UDP(udp) => udp.get_reuse_addr(),
            _ => false,
        }
    }
}
/// socket for user space,Related to network protocols and communication modes
pub struct Socket {
    /// sockets inner
    pub sk: Sock,
    /// socket type
    pub sk_type: SocketType,
    /// domain
    pub domain: SaFamily,
    /// fd flags
    pub file_inner: FileInner,
    /// some socket options
    /// send_buf_size
    pub send_buf_size: AtomicUsize,
    /// recv_buf_size
    pub recv_buf_size: AtomicUsize,
    /// Keep the default static; own a string only on setsockopt.
    pub congestion: SpinNoIrqLock<alloc::borrow::Cow<'static, str>>,
    /// socketopt dout route flag
    pub dont_route: bool,
    /// socketopt version
    pub packet_version: AtomicU32,
    // !member concerning af_alg
    /// whether af_alg or not 
    pub is_af_alg: AtomicBool,
    /// socket_af_alg addr
    pub socket_af_alg: SpinNoIrqLock<Option<SockAddrAlg>>,
    /// raw alg_cipertext
    pub ciphertext: SpinNoIrqLock<Option<Vec<u8>>>,
    /// key context
    pub alg_instance: SpinNoIrqLock<Option<AlgInstance>>
}

impl Socket {
    #[inline]
    fn poll_ready(&self, waker: &core::task::Waker, events: PollEvents, probe: bool) -> Option<PollEvents> {
        let state = match &self.sk {
            Sock::TCP(tcp) => tcp.poll_local_stream(if probe { None } else { Some(waker) },
                events.contains(PollEvents::IN), events.contains(PollEvents::OUT))?,
            Sock::UDP(udp) => {
                #[cfg(not(feature = "smp"))]
                if probe {
                    let ready = udp.probe_ready(events.contains(PollEvents::IN), events.contains(PollEvents::OUT));
                    return Some(socket_events(events, ready));
                }
                if !events.intersects(PollEvents::IN | PollEvents::OUT) {
                    return Some(if udp.watch_hangup(waker) { PollEvents::HUP } else { PollEvents::empty() });
                }
                if !udp.hung_up() && events.contains(PollEvents::IN) && !events.contains(PollEvents::OUT)
                    && udp.loopback_datagram_len().is_some()
                {
                    return Some(PollEvents::IN);
                }
                // A connected local writer needs no NIC receive scan. If
                // smoltcp's TX queue is full, keep normal polling so it can
                // drain. A read request may also need external packets.
                if !udp.hung_up() && events == PollEvents::OUT && udp.local_tx_ready() {
                    return Some(PollEvents::OUT);
                }
                poll_interfaces();
                udp.poll_now(waker, events.contains(PollEvents::IN), events.contains(PollEvents::OUT))
            }
            _ => return None,
        };
        Some(socket_events(events, state))
    }

    pub fn new(domain: SaFamily, sk_type: SocketType, non_block: bool, protocol: u8) -> Self {
        let sk = match domain {
            SaFamily::AfInet | SaFamily::AfInet6 => {
                match sk_type {
                    SocketType::STREAM => Sock::TCP(TcpSocket::new_v4_without_handle()),
                    SocketType::DGRAM => Sock::UDP(UdpSocket::new()),
                    SocketType::RAW => Sock::Raw(RawSocket::new(protocol.into())),
                    _ => Sock::TCP(TcpSocket::new_v4_without_handle()),
                }
            },
            SaFamily::AfUnix => Sock::Unix(UnixSocket {  }),
            SaFamily::Alg => Sock::TCP(TcpSocket::new_v4_without_handle()),
            _ => Sock::TCP(TcpSocket::new_v4_without_handle()),
        };
        let fd_flags = if non_block {
            sk.set_nonblocking(true);
            OpenFlags::O_RDWR | OpenFlags::O_NONBLOCK
        }else {
            OpenFlags::O_RDWR
        };

        Self {
            sk_type: sk_type,
            domain: domain,
            sk: sk,
            file_inner: FileInner {
                dentry: Arc::<usize>::new_zeroed(),
                offset: AtomicUsize::new(0),
                flags: crate::fs::vfs::file::FileFlags::new(fd_flags),
            },
            send_buf_size: AtomicUsize::new(16 * 4096),
            recv_buf_size: AtomicUsize::new(16 * 4096),
            congestion: SpinNoIrqLock::new(alloc::borrow::Cow::Borrowed("reno")),
            dont_route: false,
            is_af_alg: AtomicBool::new(false),
            socket_af_alg: SpinNoIrqLock::new(None),
            ciphertext: SpinNoIrqLock::new(None),
            alg_instance: SpinNoIrqLock::new(None),
            packet_version: AtomicU32::new(0),
        }
    }
    /// new a socket with a given socket 
    pub fn from_another(another: &Self, sk: Sock) -> Self {
        Self {
            sk: sk,
            sk_type: another.sk_type,
            domain: another.domain,
            file_inner: FileInner{
                dentry: Arc::<usize>::new_zeroed(),
                offset: AtomicUsize::new(0),
                flags: crate::fs::vfs::file::FileFlags::new(OpenFlags::O_RDWR),
            },
            send_buf_size: AtomicUsize::new(16 * 4096),
            recv_buf_size: AtomicUsize::new(16 * 4096),
            congestion: SpinNoIrqLock::new(alloc::borrow::Cow::Borrowed("reno")),
            dont_route: false,
            is_af_alg: AtomicBool::new(false),
            socket_af_alg: SpinNoIrqLock::new(None),        
            ciphertext: SpinNoIrqLock::new(None),
            alg_instance: SpinNoIrqLock::new(None),
            packet_version: AtomicU32::new(0),
        }
    }
    /// get send buf size
    pub fn get_send_buf_size(&self) -> usize {
        self.send_buf_size.load(atomic::Ordering::Acquire)
    }
    /// set send buf size
    pub fn set_send_buf_size(&self, size: usize) {
        self.send_buf_size.store(size, atomic::Ordering::Release)
    }
    // get recv buf size
    pub fn get_recv_buf_size(&self) -> usize {
        self.recv_buf_size.load(atomic::Ordering::Acquire)
    }
    /// set recv buf size
    pub fn set_recv_buf_size(&self, size: usize) {
        self.recv_buf_size.store(size, atomic::Ordering::Release)
    }
    /// get congestion state
    pub fn get_congestion(&self) -> String {
        self.congestion.lock().clone().into_owned()
    }
    /// set congestion state
    pub fn set_congestion(&self, congestion: String) {
        *self.congestion.lock() = alloc::borrow::Cow::Owned(congestion);
    }
    /// set whether is af_alg socket
    pub fn set_is_af_alg(&self, is_af_alg: bool) {
        self.is_af_alg.store(is_af_alg, atomic::Ordering::Release);
    }
    /// get whether is af_alg socket
    pub fn get_is_af_alg(&self) -> bool {
        self.is_af_alg.load(atomic::Ordering::Acquire)
    }
    /// set ciphertext
    pub fn set_ciphertext(&self, ciphertext: &[u8]) {
        *self.ciphertext.lock() = Some(ciphertext.to_vec());
    }

    pub fn set_raw_key(&self, raw_key: &[u8]) -> SockResult<()>{
        if let Some(alg_instance) = self.alg_instance.lock().as_mut(){
            Ok(alg_instance.set_key(raw_key))
        }else {
            return Err(SysError::ENOPROTOOPT);
        }
    }

    pub fn get_alg_instance(&self) -> Option<AlgInstance> {
        self.alg_instance.lock().clone()
    }

    pub fn set_packet_version(&self, version: u32) {
        self.packet_version.store(version, atomic::Ordering::Release)
    }

    pub fn get_packet_version(&self) -> u32 {
        self.packet_version.load(atomic::Ordering::Acquire)
    }
}

static ALG_WRITE_COUNTERE: AtomicUsize = AtomicUsize::new(0);

impl crate::fs::vfs::file::PollIo for Socket {
    fn poll_read(
        &self,
        cx: &mut core::task::Context<'_>,
        buf: &mut [u8],
    ) -> core::task::Poll<Result<usize, SysError>> {
        if buf.is_empty() {
            return core::task::Poll::Ready(Ok(0));
        }
        if let Sock::TCP(tcp) = &self.sk {
            return tcp.poll_loopback_read(cx, buf);
        }
        core::task::Poll::Ready(Err(SysError::EINVAL))
    }

    fn poll_write(
        &self,
        cx: &mut core::task::Context<'_>,
        buf: &[u8],
    ) -> core::task::Poll<Result<usize, SysError>> {
        if buf.is_empty() {
            return core::task::Poll::Ready(Ok(0));
        }
        if let Sock::TCP(tcp) = &self.sk {
            return tcp.poll_loopback_write(cx, buf);
        }
        core::task::Poll::Ready(Err(SysError::EINVAL))
    }
}

#[async_trait]
impl File for Socket {
    fn poll_io(&self) -> Option<&dyn crate::fs::vfs::file::PollIo> {
        if let Sock::TCP(tcp) = &self.sk {
            if tcp.is_loopback() && tcp.get_timeout().is_none() {
                return Some(self);
            }
        }
        None
    }
    #[doc ="get basic File object"]
    fn file_inner(&self) ->  &FileInner {
        &self.file_inner
    }

    #[doc = " If readable"]
    fn readable(&self) -> bool {
        true
    }

    #[doc = " If writable"]
    fn writable(&self) -> bool {
        true
    }

    fn set_flags(&self, flags: OpenFlags) {
        self.file_inner.flags.update(|_| {
            self.sk.set_nonblocking(flags.contains(OpenFlags::O_NONBLOCK));
            flags
        });
    }

    #[doc ="Read file to `UserBuffer`"]
    #[must_use]
    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        log::debug!("[Socket::read] buf len:{}", buf.len());
        if buf.len() == 0 {
            return Ok(0);
        }
        if self.domain == SaFamily::Alg && self.get_is_af_alg() {
            let mut ciphertext: crate::sync::mutex::spin_mutex::MutexGuard<'_, Option<Vec<u8>>, SpinNoIrq> = self.ciphertext.lock();
            if let Some(cipher_text) = ciphertext.as_mut() {
               unsafe {
                    core::ptr::copy_nonoverlapping(cipher_text.as_ptr(), buf.as_mut_ptr(), cipher_text.len());
               }
                return Ok(cipher_text.len());
            }else {
                return Err(SysError::EINVAL);
            }
        }
        self.sk.recv(buf).await.map(|e|e.0)
    }

    #[doc = " Write `UserBuffer` to file"]
    #[must_use]
    async fn write(& self, buf: &[u8]) -> Result<usize, SysError> {
        if buf.len() == 0 {
            return Ok(0);
        }
        log::debug!("buf len: {}", buf.len());
        if self.domain == SaFamily::Alg && self.get_is_af_alg() {
            encode_raw(self, buf)?;
            ALG_WRITE_COUNTERE.fetch_add(1, Ordering::SeqCst);
            return Ok(buf.len());
        }
        self.sk.send(buf, None).await.map(|e|e)
    }

    #[cfg(not(feature = "smp"))]
    fn poll_probe(&self, waker: &core::task::Waker, events: PollEvents) -> Option<PollEvents> {
        self.poll_ready(waker, events, true)
    }

    fn poll_now(&self, waker: &core::task::Waker, events: PollEvents) -> Option<PollEvents> {
        self.poll_ready(waker, events, false)
    }

    async fn base_poll(&self, events:PollEvents) -> PollEvents {
        // epoll calls base_poll directly. Keep direction-only and HUP-only
        // subscriptions identical to the synchronous poll path.
        if let Some(ready) = self.poll_now(&crate::utils::get_waker().await, events) {
            return ready;
        }
        if let Sock::SocketPair(socket_pair) = &self.sk {
            return socket_pair.poll(events).await;
        }else {
            if !matches!(&self.sk, Sock::TCP(tcp) if tcp.is_loopback()) {
                poll_interfaces();
            }
            socket_events(events, self.sk.poll().await)
        }
    }

    fn dentry(&self) -> Option<Arc<dyn Dentry>> {
        None
    }
}


// ugly, now use empty inode and dentry 
// to compatiable with file system
// TODO: change Socket to inode
// use SocketFile to provide file interface for Socket

pub struct SocketInode {
    inode_inner: InodeInner,
}

impl SocketInode {
    pub fn new() -> Self {
        Self {
            inode_inner: InodeInner::new(None, InodeMode::SOCKET, 0)
        }
    }
}

impl Inode for SocketInode {
    fn inode_inner(&self) -> &InodeInner {
        &self.inode_inner
    }
}

pub struct SocketDentry {
    dentry_inner: DentryInner,
}

impl SocketDentry {
    pub fn new(name: &str, parent: Option<Arc<dyn Dentry>>) -> Self {
        Self {
            dentry_inner: DentryInner::new(name, parent)
        }
    }
}

unsafe impl Sync for SocketDentry {}
unsafe impl Send for SocketDentry {}

impl Dentry for SocketDentry {
    fn new(
            &self,
            name: &str,
            parent: Option<Arc<dyn Dentry>>,
        ) -> Arc<dyn Dentry> {
        Arc::new(SocketDentry::new(name, parent))
    }

    fn dentry_inner(&self) -> &DentryInner {
        &self.dentry_inner
    }

    // open a socket file
    fn open(self: Arc<Self>, _flags: OpenFlags) -> Option<Arc<dyn File>> {
        Some(
            Arc::new(
                Socket::new(
                    SaFamily::AfUnix, 
                    SocketType::RAW, 
                    false,
                    1
                )
            )
        )
    }
}

/// for alg socket
impl Socket {
    // For AF_ALG sockets, accept() behaves differently than for 
    // traditional network sockets. Instead of accepting a network 
    // connection, it creates a child socket (also called a "request 
    // socket"). This child socket is used for the actual data 
    // transmission (encryption or decryption operations). 
    // Typically, you call accept() to obtain a new child socket 
    // for each encryption or decryption operation.
    pub fn accept_alg(&self) -> SockResult<Self> {
        if self.domain != SaFamily::Alg || !self.get_is_af_alg() {
            return Err(SysError::EOPNOTSUPP);
        }
        Ok(Socket {
            sk: Sock::TCP(TcpSocket::new_v4_without_handle()),
            sk_type: self.sk_type,
            domain: self.domain.clone(),
            file_inner: FileInner{
                dentry: Arc::<usize>::new_zeroed(),
                offset: AtomicUsize::new(0),
                flags: crate::fs::vfs::file::FileFlags::new(OpenFlags::O_RDWR),
            },
            send_buf_size: AtomicUsize::new(16 * 4096),
            recv_buf_size: AtomicUsize::new(16 * 4096),
            congestion: SpinNoIrqLock::new(alloc::borrow::Cow::Borrowed("reno")),
            dont_route: false,
            is_af_alg: AtomicBool::new(true),
            socket_af_alg: SpinNoIrqLock::new(self.socket_af_alg.lock().clone()),        
            ciphertext: SpinNoIrqLock::new(self.ciphertext.lock().clone()),
            alg_instance: SpinNoIrqLock::new(self.alg_instance.lock().clone()),
            packet_version: AtomicU32::new(0),
        })
    }
}

fn socket_events(events: PollEvents, state: PollState) -> PollEvents {
    let mut ready = PollEvents::empty();
    if state.readable {
        ready |= events & PollEvents::IN;
    }
    if state.writable {
        ready |= events & PollEvents::OUT;
    }
    if state.hangup {
        ready |= PollEvents::HUP;
    }
    ready
}
