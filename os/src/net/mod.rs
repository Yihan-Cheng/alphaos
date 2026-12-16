use core::{ops::DerefMut, sync::atomic::{AtomicU64, AtomicUsize, Ordering}, time::Duration};

use alloc::{boxed::Box, collections::btree_map::BTreeMap, vec,vec::Vec};
use listen_table::ListenTable;
use log::info;
use rand::{rngs::SmallRng, Rng, SeedableRng};
use smoltcp::{iface::{Config, Interface, SocketHandle, SocketSet}, phy::Medium, socket::{tcp::{Socket, SocketBuffer}, AnySocket}, time::Instant, wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpListenEndpoint, Ipv4Address, Ipv6Address}};
use socket::SockResult;
use spin::{Lazy, Once};
use strum::FromRepr;

use crate::{devices::{net::NetDeviceWrapper, NetDevice}, drivers::net::{init_network_device, loopback::LoopbackDevice}, net::addr::{LOCAL_IPV4, UNSPECIFIED_LISTEN_ENDPOINT}, sync::{mutex::{SpinNoIrq, SpinNoIrqLock}, UPSafeCell}, syscall::{net::Protocol, SysError}, timer::{get_current_time_duration, get_current_time_us, timer::{Timer, TimerEvent, TIMER_MANAGER}}};
/// Network Address Module
pub mod addr;
/// alg Module
pub mod crypto;
/// Network Socket Module
pub mod socket;
/// TCP Module
pub mod tcp;
mod tcp_loopback;
/// udp Module
pub mod udp;
mod udp_loopback;
/// A Listen Table for Server to allocte port
pub mod listen_table;
/// socketpair concerning
pub mod socketpair;
/// raw socket
pub mod raw;
#[repr(u16)]
#[derive(Debug, Clone, Copy, FromRepr, PartialEq, Eq, PartialOrd, Ord)]
/// socket address family, used for syscalls
/// 参考：https://code.dragonos.org.cn/xref/linux-5.19.10/include/linux/socket.h#180
pub enum SaFamily {
    /// unspec
    Unspec = 0,
    /// unix
    AfUnix = 1,
    /// ipv4
    AfInet = 2,
    /// AF_AX25 表示AMPR AX.25的socket
    AX25 = 3,
    /// AF_IPX 表示IPX的socket
    IPX = 4,
    /// AF_APPLETALK 表示Appletalk的socket
    Appletalk = 5,
    /// AF_NETROM 表示AMPR NET/ROM的socket
    Netrom = 6,
    /// AF_BRIDGE 表示多协议桥接的socket
    Bridge = 7,
    /// AF_ATMPVC 表示ATM PVCs的socket
    Atmpvc = 8,
    /// AF_X25 表示X.25的socket
    X25 = 9,
    // /// ipv6
    AfInet6 = 10,
    /// AF_ROSE 表示AMPR ROSE的socket
    Rose = 11,
    /// AF_DECnet Reserved for DECnet project
    Decnet = 12,
    /// AF_NETBEUI Reserved for 802.2LLC project
    Netbeui = 13,
    /// AF_SECURITY 表示Security callback的伪AF
    Security = 14,
    /// AF_KEY 表示Key management API
    Key = 15,
    /// AF_NETLINK 表示Netlink的socket
    Netlink = 16,
    /// AF_PACKET 表示Low level packet interface
    Packet = 17,
    /// AF_ASH 表示Ash
    Ash = 18,
    /// AF_ECONET 表示Acorn Econet
    Econet = 19,
    /// AF_ATMSVC 表示ATM SVCs
    Atmsvc = 20,
    /// AF_RDS 表示Reliable Datagram Sockets
    Rds = 21,
    /// AF_SNA 表示Linux SNA Project
    Sna = 22,
    /// AF_IRDA 表示IRDA sockets
    Irda = 23,
    /// AF_PPPOX 表示PPPoX sockets
    Pppox = 24,
    /// AF_WANPIPE 表示WANPIPE API sockets
    WanPipe = 25,
    /// AF_LLC 表示Linux LLC
    Llc = 26,
    /// AF_IB 表示Native InfiniBand address
    /// 介绍：https://access.redhat.com/documentation/en-us/red_hat_enterprise_linux/9/html-single/configuring_infiniband_and_rdma_networks/index#understanding-infiniband-and-rdma_configuring-infiniband-and-rdma-networks
    Ib = 27,
    /// AF_MPLS 表示MPLS
    Mpls = 28,
    /// AF_CAN 表示Controller Area Network
    Can = 29,
    /// AF_TIPC 表示TIPC sockets
    Tipc = 30,
    /// AF_BLUETOOTH 表示Bluetooth sockets
    Bluetooth = 31,
    /// AF_IUCV 表示IUCV sockets
    Iucv = 32,
    /// AF_RXRPC 表示RxRPC sockets
    Rxrpc = 33,
    /// AF_ISDN 表示mISDN sockets
    Isdn = 34,
    /// AF_PHONET 表示Phonet sockets
    Phonet = 35,
    /// AF_IEEE802154 表示IEEE 802.15.4 sockets
    Ieee802154 = 36,
    /// AF_CAIF 表示CAIF sockets
    Caif = 37,
    /// AF_ALG 表示Algorithm sockets
    Alg = 38,
    /// AF_NFC 表示NFC sockets
    Nfc = 39,
    /// AF_VSOCK 表示vSockets
    Vsock = 40,
    /// AF_KCM 表示Kernel Connection Multiplexor
    Kcm = 41,
    /// AF_QIPCRTR 表示Qualcomm IPC Router
    Qipcrtr = 42,
    /// AF_SMC 表示SMC-R sockets.
    /// reserve number for PF_SMC protocol family that reuses AF_INET address
    /// family
    Smc = 43,
    /// AF_XDP 表示XDP sockets
    Xdp = 44,
    /// AF_MCTP 表示Management Component Transport Protocol
    Mctp = 45,
    /// AF_MAX 表示最大的地址族
    Max = 46,
}

impl TryFrom<u16> for SaFamily {
    type Error = crate::syscall::sys_error::SysError;
    fn try_from(value: u16) -> Result<Self,Self::Error> {
        match Self::from_repr(value){
            Some(family) => Ok(family),
            None => Err(SysError::EINVAL ),
        }
    }
}

/// shutdown flag used in shutdown() syscall
///RD
pub const SHUTRD: u8 = 0;
///WR
pub const SHUTWR: u8 = 1;
///RDWR
pub const SHUTRDWR: u8 = 2;

/// SHUT_RD
pub const RCV_SHUTDOWN: u8 = 1;
/// SHUT_WR
pub const SEND_SHUTDOWN: u8 = 2;
/// SHUT_RDWR
pub const SHUTDOWN_MASK: u8 = 3;

const IP_PREFIX: u8 = 24;
const IP: &str = match option_env!("IP") {
    Some(ip) => ip,
    None => "",
};

const SOCK_RAND_SEED: u64 = 404;// for random port allocation
const CONFIG_RANDOM_SEED: u64 = 0x3A0C_1495_BC68_9A2C; // for smoltcp random seed
const PORT_START: u16 = 0xc000; // 49152
const PORT_END: u16 = 0xffff;   // 65535

const LISTEN_QUEUE_SIZE: usize = 512;
static LISTEN_TABLE: Lazy<ListenTable> = Lazy::new(ListenTable::new);

/// A wrapper for SocketSet in smoltcp
pub struct SocketSetWrapper<'a>(SpinNoIrqLock<SocketSet<'a>>) ; 
pub static SOCKET_SET: Lazy<SocketSetWrapper> = Lazy::new(SocketSetWrapper::new);

const IPV4_DEFAULT_MSS: u16 = 536;
static TCP_PEER_MSS: Lazy<SpinNoIrqLock<BTreeMap<SocketHandle, u16>>> =
    Lazy::new(|| SpinNoIrqLock::new(BTreeMap::new()));

pub fn tcp_ipv4_segment_size(handle: SocketHandle) -> u16 {
    use smoltcp::wire::{IPV4_HEADER_LEN, TCP_HEADER_LEN};
    let local_mss = ETH0.get().map_or(IPV4_DEFAULT_MSS, |interface| {
        (interface.ip_mtu.saturating_sub(IPV4_HEADER_LEN + TCP_HEADER_LEN))
            .min(u16::MAX as usize) as u16
    });
    TCP_PEER_MSS.lock().get(&handle).copied().unwrap_or(IPV4_DEFAULT_MSS).min(local_mss)
}

/// TCP RX and TX buffer size
pub const TCP_RX_BUF_LEN: usize = 128 * 1024;
/// TCP RX and TX buffer size
pub const TCP_TX_BUF_LEN: usize = 128 * 1024;
// A short-lived local connection otherwise allocates and clears 1 MiB
// across its two endpoints. Keep at most one pair outside the socket set.
static IDLE_LOOPBACK_TCP: SpinNoIrqLock<Vec<Socket<'static>>> = SpinNoIrqLock::new(Vec::new());

const UDP_RX_BUF_LEN: usize = 256 * 1024;
const UDP_TX_BUF_LEN: usize = 128 * 1024;
const RAW_RX_BUF_LEN: usize = 64 * 1024;
const RAW_TX_BUF_LEN: usize = 64 * 1024;

static ETH0: Once<InterfaceWrapper> = Once::new();
/// A wrapper for interface in smoltcp
struct InterfaceWrapper {
    /// The name of the network interface.
    name: &'static str,
    /// The Ethernet address of the network interface.
    ether_addr: EthernetAddress,
    /// The device wrapper protected by a SpinNoIrqLock to ensure thread-safe access.
    dev: SpinNoIrqLock<NetDeviceWrapper>,
    /// The network interface protected by a SpinNoIrqLock to ensure thread-safe
    /// access.
    iface: SpinNoIrqLock<Interface>,
    ip_mtu: usize,
}

impl InterfaceWrapper {
    fn new(name: &'static str, dev: Box<dyn NetDevice>, ether_addr: EthernetAddress) -> Self {
        let capabilities = dev.capabilities();
        let mut config = match capabilities.medium {
            Medium::Ethernet => Config::new(HardwareAddress::Ethernet(ether_addr)),
            Medium::Ip => Config::new(HardwareAddress::Ip),
        };
        config.random_seed = CONFIG_RANDOM_SEED;
        let mut raw_dev = NetDeviceWrapper::new(dev);
        let iface = SpinNoIrqLock::new(Interface::new(config, &mut raw_dev, Self::current_time()));
        Self {
            name,
            ether_addr,
            dev:SpinNoIrqLock::new(raw_dev),
            iface,
            ip_mtu: capabilities.ip_mtu(),
        }
    }
    pub fn name(&self) -> &str {
        self.name
    }

    pub fn ethernet_address(&self) -> EthernetAddress {
        self.ether_addr
    }
    fn current_time() -> Instant {
        Instant::from_micros_const(get_current_time_us() as i64)
    }
    /// poll the interface to detect device status then poll sockets
    pub fn poll(&self, sockets: &SpinNoIrqLock<SocketSet>) -> Instant {
        let mut dev =  self.dev.lock();
        let mut iface = self.iface.lock();
        let mut sockets = sockets.lock();
        let timestamp = Self::current_time();
        let res = iface.poll(timestamp, dev.deref_mut(), &mut sockets);
        // log::warn!("[net::InterfaceWrapper::poll] does something have been changed? {res:?}");
        timestamp
    }
    /// check the interface and call poll socket_handle to detect device status then poll sockets
    pub fn check_poll(&self, timestamp: Instant, sockets: &SpinNoIrqLock<SocketSet>) {
        self.schedule_poll(timestamp, sockets, true);
    }

    fn schedule_poll(&self, timestamp: Instant, sockets: &SpinNoIrqLock<SocketSet>, idle_poll: bool) {
        let delay = {
            let mut iface = self.iface.lock();
            let mut sockets = sockets.lock();
            iface.poll_delay(timestamp, &mut sockets).map(smol_dur_to_core_cur)
        };
        match delay {
            Some(Duration::ZERO) => {
                self.poll(sockets);
            }
            Some(delay) => {
                let next_poll_deadline = delay +  Duration::from_micros(timestamp.total_micros() as u64);
                if next_poll_deadline <= get_current_time_duration() {
                    self.poll(sockets);
                } else {
                    NetPollTimer::schedule(next_poll_deadline);
                }
            }
            None if idle_poll => {
                NetPollTimer::schedule(get_current_time_duration() + Duration::from_millis(2));
            }
            None => {}
        }
    }

}
/// random port alloc
pub fn get_ephemeral_port() -> SockResult<u16> {
    const PORT_START: u16 = 0xc000;
    const PORT_END: u16 = 0xffff;
    static CURR: SpinNoIrqLock<u16> = SpinNoIrqLock::new(PORT_START);
    let mut curr = CURR.lock();
    let mut tries = 0;
    while tries <= PORT_END - PORT_START {
        let port = *curr;
        if *curr == PORT_END {
            *curr = PORT_START;
        } else {
            *curr += 1;
        }
        if LISTEN_TABLE.can_listen(port) {
            return Ok(port);
        }
        tries += 1;
    }
    log::warn!("no avaliable ports!");
    Err(SysError::EADDRINUSE)
}

impl <'a> SocketSetWrapper<'a> {
    fn new() -> Self {
        let socket_set = SocketSet::new(vec![]);
        Self(SpinNoIrqLock::new(socket_set))
    }
    /// allocate tx buffer and rx buffer ,return a Socket struct in smoltcp
    fn new_tcp_socket(peer: IpAddress) -> smoltcp::socket::tcp::Socket<'a> {
        let loopback = matches!(peer, IpAddress::Ipv4(addr) if addr.is_loopback());
        if loopback {
            if let Some(socket) = IDLE_LOOPBACK_TCP.lock().pop() {
                // Both callers run smoltcp connect/listen (which reset the
                // queues and sequence state) before publishing the handle.
                return socket;
            }
        }
        let rx_capacity = if loopback { 2 * TCP_RX_BUF_LEN } else { TCP_RX_BUF_LEN };
        let tx_capacity = if loopback { 2 * TCP_TX_BUF_LEN } else { TCP_TX_BUF_LEN };
        let mut socket = Socket::new(
            SocketBuffer::new(vec![0; rx_capacity]),
            SocketBuffer::new(vec![0; tx_capacity]),
        );
        if loopback {
            socket.set_ack_delay(None);
        }
        socket
    }
    /// allocate a udp socket, return a Socket struct in smoltcp
    pub fn new_udp_socket() -> smoltcp::socket::udp::Socket<'a> {
        let rx_buffer = smoltcp::socket::udp::PacketBuffer::new(
            vec![smoltcp::socket::udp::PacketMetadata::EMPTY; 256],
            vec![0; UDP_RX_BUF_LEN], 
        );
        let tx_buffer = smoltcp::socket::udp::PacketBuffer::new(
            vec![smoltcp::socket::udp::PacketMetadata::EMPTY; 8],
            vec![0; UDP_TX_BUF_LEN],
        );
        smoltcp::socket::udp::Socket::new(rx_buffer, tx_buffer)
    }
    /// allocate a raw socket, return a Socket struct in smoltcp
    pub fn new_raw_socket(protocol: smoltcp::wire::IpProtocol) -> smoltcp::socket::raw::Socket<'a> {
        use smoltcp::socket::raw::{Socket, PacketBuffer, PacketMetadata};
        let rx_buffer = PacketBuffer::new(
        vec![PacketMetadata::EMPTY; 8],
        vec![0; RAW_RX_BUF_LEN],
        );
        let tx_buffer = PacketBuffer::new(
        vec![PacketMetadata::EMPTY; 8],
        vec![0; RAW_TX_BUF_LEN],
        );
        Socket::new(smoltcp::wire::IpVersion::Ipv4, protocol, rx_buffer, tx_buffer)
    }
    /// add a socket to the set , return a socket_handle
    pub fn add_socket<T:AnySocket<'a>>(&self, socket: T) -> SocketHandle {
        let handle = self.0.lock().add(socket);
        // info!("[SocketSetWrapper] add_socket handle {:?}" , handle);
        handle
    }
    /// use a ref of socket and do something with it
    pub fn with_socket<T: AnySocket<'a>, R, F>(&self, handle: SocketHandle, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        let set = self.0.lock();
        let socket = set.get(handle);
        f(socket)
    }
    /// use a mut ref of socket and do something with it
    pub fn with_socket_mut<T: AnySocket<'a>, R, F>(&self, handle: SocketHandle, f: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        let mut set = self.0.lock();
        let socket = set.get_mut(handle);
        f(socket)
    }
    /// wrapper for eth timed poll
    pub fn poll_interfaces(&self) -> Instant {
        ETH0.get()
        .unwrap()
        .poll(&self.0)
    }
    /// wrapper for eth timed check_polled
    pub fn check_poll(&self, timestamp: Instant) {
        ETH0.get()
        .unwrap()
        .check_poll(timestamp, &self.0)
    }

}

// Run the protocol stack only around operations that actually need it.
// A reader woken by a local queue can consume its data without scanning
// every socket. An empty queue still arms both wakeups before sleeping.
fn with_stack_poll<T>(nonblocking: bool, operation: impl FnOnce() -> SockResult<T>) -> SockResult<T> {
    if nonblocking {
        return operation();
    }
    let timestamp = SOCKET_SET.poll_interfaces();
    let result = operation();
    SOCKET_SET.check_poll(timestamp);
    result
}

async fn wait_for_io<T>(
    nonblocking: bool,
    mut attempt: impl FnMut() -> SockResult<T>,
) -> SockResult<T> {
    loop {
        match attempt() {
            Err(SysError::EAGAIN) if !nonblocking => crate::utils::suspend_now().await,
            result => return result,
        }
        let task = crate::task::current_task().unwrap();
        if task.with_sig_manager(|signals| signals.io_interrupted()) {
            return Err(SysError::EINTR);
        }
    }
}

// A successful write may still be waiting for the peer to reopen its
// receive window. Keep the socket in smoltcp until the FIN is acknowledged.
// Each loopback socket owns 512 KiB of queues. Bound detached storage to 8 MiB.
const MAX_DRAINING_TCP: usize = 16;
static DRAINING_TCP: AtomicUsize = AtomicUsize::new(0);

struct TcpDrain {
    handle: SocketHandle,
    deadline: Duration,
}

impl TcpDrain {
    fn pending(socket: &Socket<'_>) -> bool {
        use smoltcp::socket::tcp::State;
        matches!(socket.state(), State::FinWait1 | State::Closing | State::LastAck)
            && socket.remote_endpoint().is_some_and(|peer| peer.addr == LOCAL_IPV4)
    }
}

impl TimerEvent for TcpDrain {
    fn callback(self: Box<Self>) -> Option<Timer> {
        // This timer is the sole owner of the handle. Do not recycle the
        // slot while another callback can still refer to it.
        SOCKET_SET.poll_interfaces();
        if SOCKET_SET.with_socket(self.handle, Self::pending) {
            let now = get_current_time_duration();
            if now < self.deadline {
                return Some(Timer::new(now + Duration::from_millis(10), self));
            }
            SOCKET_SET.with_socket_mut(self.handle, Socket::abort);
            SOCKET_SET.poll_interfaces();
        }
        SOCKET_SET.remove(self.handle);
        DRAINING_TCP.fetch_sub(1, Ordering::Relaxed);
        None
    }
}

impl SocketSetWrapper<'static> {
    fn close_tcp(&self, handle: SocketHandle) {
        if self.with_socket(handle, TcpDrain::pending) {
            if DRAINING_TCP.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < MAX_DRAINING_TCP).then_some(n + 1)
            }).is_ok() {
                let now = get_current_time_duration();
                let drain = TcpDrain { handle, deadline: now + Duration::from_secs(5) };
                TIMER_MANAGER.add_timer(Timer::new(now + Duration::from_millis(10), Box::new(drain)));
                return;
            }
            // At capacity, notify the peer instead of silently losing a FIN.
            self.with_socket_mut(handle, Socket::abort);
            self.poll_interfaces();
        }
        self.remove(handle);
    }

    pub fn remove(&self, handle: SocketHandle) {
        let removed = {
            let mut sockets = self.0.lock();
            let socket = sockets.remove(handle);
            TCP_PEER_MSS.lock().remove(&handle);
            socket
        };
        if let smoltcp::socket::Socket::Tcp(mut tcp) = removed {
            // The final ACK in LastAck clears smoltcp's tuple. Only
            // new_tcp_socket's loopback branch builds this buffer pair.
            // A detached closed endpoint is reusable even without a peer.
            let local = match tcp.remote_endpoint() {
                Some(peer) => peer.addr == LOCAL_IPV4,
                None => tcp.state() == smoltcp::socket::tcp::State::Closed,
            };
            if local && tcp.recv_capacity() == 2 * TCP_RX_BUF_LEN
                && tcp.send_capacity() == 2 * TCP_TX_BUF_LEN
            {
                // Detach first: abort must never emit a new RST on the wire.
                // Clear registered wakers and options that survive reset().
                tcp.abort();
                tcp.set_keep_alive(None);
                tcp.set_timeout(None);
                tcp.set_hop_limit(None);
                tcp.set_nagle_enabled(true);
                let mut idle = IDLE_LOOPBACK_TCP.lock();
                if idle.len() < 2 {
                    idle.push(tcp);
                }
            }
        }
        log::debug!("socket {:?}: destroyed", handle);
    }
}

/// Poll the network stack.
///
/// It may receive packets from the NIC and process them, and transmit queued
/// packets to the NIC.
pub fn poll_interfaces() -> smoltcp::time::Instant {
    SOCKET_SET.poll_interfaces()
}
/// modify the socket first, a helper method for use smoltcp consume
pub fn modify_packet(buf: &[u8], sockets: &mut SocketSet<'_>, is_ethernet: bool) ->Result<(), smoltcp::wire::Error>{
    use smoltcp::{phy::ChecksumCapabilities, socket::Socket as ProtocolSocket,
                  wire::{EthernetFrame, IpProtocol, Ipv4Packet, TcpPacket, TcpRepr}};
    // Fast path for loopback/IP medium: skip non-TCP packets immediately without full parsing
    if !is_ethernet && buf.len() >= 10 && buf[9] != u8::from(IpProtocol::Tcp) {
        return Ok(());
    }
    let ipv4_packet = if is_ethernet {
        let ether_frame = EthernetFrame::new_checked(buf)?;
        Ipv4Packet::new_checked(ether_frame.payload())?
    } else {
        Ipv4Packet::new_checked(buf)?
    };
    if ipv4_packet.next_header() == IpProtocol::Tcp {
        let tcp_packet = TcpPacket::new_checked(ipv4_packet.payload())?;
        if tcp_packet.syn() {
            let source = (ipv4_packet.src_addr(), tcp_packet.src_port()).into();
            let destination = (ipv4_packet.dst_addr(), tcp_packet.dst_port()).into();
            let handle = if tcp_packet.ack() {
                sockets.iter().find_map(|(handle, socket)| match socket {
                    ProtocolSocket::Tcp(tcp) if tcp.state() == smoltcp::socket::tcp::State::SynSent
                        && tcp.local_endpoint() == Some(destination)
                        && tcp.remote_endpoint() == Some(source) => Some(handle),
                    _ => None,
                })
            } else {
                LISTEN_TABLE.handle_coming_packet(source, destination, sockets)
            };
            if let Some(handle) = handle {
                let mss = TcpRepr::parse(
                    &tcp_packet, &source.addr, &destination.addr, &ChecksumCapabilities::ignored(),
                ).ok().and_then(|repr| repr.max_seg_size).filter(|value| *value != 0)
                    .unwrap_or(IPV4_DEFAULT_MSS);
                TCP_PEER_MSS.lock().insert(handle, mss);
            }
        }
    }
    Ok(())
}
// function or struct concerning time ,from microseconds to smoltcp::time::Instant, from core::time::Duration to smoltcp::time::Duration
/// timer for network poll
static NEXT_NET_POLL: AtomicU64 = AtomicU64::new(u64::MAX);

struct NetPollTimer(u64);

impl NetPollTimer {
    fn schedule(deadline: Duration) {
        let micros = deadline.as_micros() as u64;
        if NEXT_NET_POLL.fetch_min(micros, Ordering::AcqRel) > micros {
            TIMER_MANAGER.add_timer(Timer::new(deadline, Box::new(Self(micros))));
        }
    }
}

impl TimerEvent for NetPollTimer {
    fn callback(self: Box<Self>) -> Option<Timer> {
        if NEXT_NET_POLL.compare_exchange(self.0, u64::MAX, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            let timestamp = SOCKET_SET.poll_interfaces();
            ETH0.get().unwrap().schedule_poll(timestamp, &SOCKET_SET.0, false);
        }
        None
    }
}
/// from core::time::Duration to smoltcp::time::Duration
pub fn smol_dur_to_core_cur(duration: smoltcp::time::Duration) -> core::time::Duration {
    core::time::Duration::from_micros(duration.total_micros())
}

pub fn init_network(dev: Box<dyn NetDevice>, dev_flag: bool) {
    info!("Initialize network");
    let ehter_addr = EthernetAddress(dev.mac_address().0);
    let eth0 = InterfaceWrapper::new("eth0", dev, ehter_addr);
    let gateway: IpAddress = match option_env!("GATEWAY") {
        Some(gw) => {
            gw.parse().unwrap()
        },
        None => {
            "".parse().unwrap()
        }
    };
    let ip = if dev_flag {
        IP.parse().unwrap()
    }else {
        "127.0.0.1".parse().unwrap()
    };
    unsafe { LOCAL_IP = ip };
    let ip_addrs = if dev_flag {
        vec![IpCidr::new(IP.parse().unwrap(), 8),IpCidr::new(ip, IP_PREFIX)]
    }else {
        vec![IpCidr::new(ip, 8)]
    };
    eth0.iface.lock().update_ip_addrs(|inner_ip_addrs|{
        inner_ip_addrs.extend(ip_addrs);
    });
    match gateway {
        IpAddress::Ipv4(gateway_v4) => {
            eth0.iface.lock().routes_mut().add_default_ipv4_route(gateway_v4).unwrap();
        }
        _ => {}
    }
    ETH0.call_once(|| eth0);

    info!("created net interface {:?}:", ETH0.get().unwrap().name());
    info!("  ether:    {}", ETH0.get().unwrap().ethernet_address());
    info!("  ip:       {}", ip);
    info!("  gateway:  {}", gateway);
    
}


/// Unix Sock
pub struct UnixSocket {}

/// ip white list
pub const LOCAL_IPS: &[IpAddress] = &[
    IpAddress::v4(127, 0, 0, 1),
    IpAddress::v4(0, 0, 0, 0),
    IpAddress::v4(10,250,225,200)
    //  // IPv6 loopback (::1)
    // IpAddress::Ipv6(smoltcp::wire::Ipv6Address::LOOPBACK),
    
    // // IPv6 unspecified address (::)
    // IpAddress::Ipv6(smoltcp::wire::Ipv6Address::UNSPECIFIED),
];

pub static mut LOCAL_IP: IpAddress = LOCAL_IPV4;
