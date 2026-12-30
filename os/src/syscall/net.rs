// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lwext4_rust via PACTHEMAN123/ext4fs @ 6de4d23 (see Cargo.lock and THIRD_PARTY.md).
// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
use core::{any::Any, clone, f32::consts::E, mem, net::Ipv4Addr, option, panic, ptr::{self, copy_nonoverlapping}};

use alloc::{ffi::CString, string::{String, ToString}, sync::Arc, task, vec::Vec,vec};
use fatfs::{info, warn};
use hal::{addr, instruction::{Instruction, InstructionHal}, println};
use lwext4_rust::bindings::EXT4_SUPERBLOCK_FLAGS_TEST_FILESYS;
use smoltcp::{socket::dns::Socket, time::Duration, wire::{IpAddress, IpProtocol, Ipv4Address}};

use crate::{config::PAGE_SIZE, fs::{pipefs, vfs::{file::open_file, File}, OpenFlags}, mm::{UserPtr, UserPtrRaw, UserSliceRaw}, net::{addr::{SockAddr, SockAddrIn4, SockAddrIn6, SockAddrUn}, crypto::{encode, AlgInstance, AlgType, SockAddrAlg}, socket::{self, Sock, SockResult}, socketpair::make_socketpair, tcp::TcpSocket, SaFamily, SOCKET_SET}, signal::SigSet, syscall::{misc::UTS, process}, task::{current_task, fs::{FdFlags, FdInfo}, task::TaskControlBlock}, timer::ffi::TimeVal, utils::yield_now};

use super::{IoVec, SysError, SysResult};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
/// Socket types
pub enum SocketType {
    /// TCP
    STREAM = 1,
    /// UDP
    DGRAM = 2,
    /// Raw IP
    RAW = 3,
    /// RDM
    RDM = 4,
    /// Seq Packet
    SEQPACKET = 5,
    /// DCCP
    DCCP = 6,
    /// Packet
    PACKET = 10,
}

impl TryFrom<i32> for SocketType {
    type Error = SysError;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::STREAM),
            2 => Ok(Self::DGRAM),
            3 => Ok(Self::RAW),
            4 => Ok(Self::RDM),
            5 => Ok(Self::SEQPACKET),
            6 => Ok(Self::DCCP),
            10 => Ok(Self::PACKET),
            _ => Err(Self::Error::EINVAL),
        }
    }
}

/// Set O_NONBLOCK flag on the open fd
pub const SOCK_NONBLOCK: i32 = 0x800;
/// Set FD_CLOEXEC flag on the new fd
pub const SOCK_CLOEXEC: i32 = 0x80000;

/// specifiy the protocol to be used with the socket
#[derive(Clone, PartialEq, Eq, Debug)]
#[repr(usize)]
#[allow(non_camel_case_types)]
pub enum Protocol{
    IP            = 0,
    /// ICMPv4
    ICMP          = 1,
    /// IGMP
    IGMP          = 2,
    ETH_P_ALL     = 3, 
    /// TCP（SOCK_STREAM 的默认）
    TCP           = 6,
    /// EGP
    EGP           = 8,
    /// PUP
    PUP           = 12,
    /// UDP（SOCK_DGRAM 的默认）
    UDP           = 17,
    /// IDP
    IDP           = 22,
    /// IPv6 路由头
    IPv6         = 41,
    /// ICMPv6
    ICMPv6       = 58,
    IPPROTO_UDPLITE = 136,
    IPPROTO_SCTP = 132,
    ALG_OP_AEAD = 768,
}

impl TryFrom<usize> for Protocol {
    type Error = SysError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::IP),
            1 => Ok(Self::ICMP),
            2 => Ok(Self::IGMP),    
            3 => Ok(Self::ETH_P_ALL),
            6 => Ok(Self::TCP),
            8 => Ok(Self::EGP),
            12 => Ok(Self::PUP),
            17 => Ok(Self::UDP),
            22 => Ok(Self::IDP),    
            41 => Ok(Self::IPv6),
            58 => Ok(Self::ICMPv6),
            136 => Ok(Self::IPPROTO_UDPLITE),
            132 => Ok(Self::IPPROTO_SCTP),
            768 => Ok(Self::ALG_OP_AEAD),
            _ => Err(Self::Error::EINVAL),
        }
    }
}

impl Protocol {
    pub fn check_socket_type(self, socket_type: SocketType) -> bool {
        match socket_type {
            SocketType::STREAM | SocketType::SEQPACKET | SocketType::RAW => {
                if self != Protocol::TCP && self != Protocol::IP && self != Protocol::ETH_P_ALL {
                    return false;
                } 
            }
            SocketType::DGRAM => {
                if self != Protocol::UDP && self != Protocol::IP && self != Protocol::IPPROTO_UDPLITE {
                    return false;
                }
            }
            _ => {
                return false;
            }
        }
        true
    }
}
/// create an endpoint for communication and returns a file decriptor refers to the endpoint
/// Since Linux 2.6.27, the type argument serves a second purpose: in
///addition to specifying a socket type, it may include the bitwise
///OR of any of the following values, to modify the behavior of
///socket():
// SOCK_NONBLOCK
//        Set the O_NONBLOCK file status flag on the open file
//        description (see open(2)) referred to by the new file
//        descriptor.  Using this flag saves extra calls to fcntl(2)
//        to achieve the same result.

// SOCK_CLOEXEC
//        Set the close-on-exec (FD_CLOEXEC) flag on the new file
//        descriptor.  See the description of the O_CLOEXEC flag in
//        open(2) for reasons why this may be useful.
pub fn sys_socket(domain: usize, types: i32, protocol: usize) -> SysResult {
    if domain <= 0 || domain > 255 {
        return Err(SysError::EAFNOSUPPORT);
    }
    log::debug!("[sys_socket] domain: {:?}, types: {:?}, protocol: {:?}", domain, types, protocol);
    let domain = SaFamily::try_from(domain as u16)?;
    // let s_type = SocketType::try_from(types as i32)?;
    // if s_type == SocketType::RAW && domain!= SaFamily::Packet {
    //     return Err(SysError::EPROTONOSUPPORT);
    // }
    let mut types = types as i32;
    let mut nonblock = false;
    // file descriptor flags
    let mut flags = OpenFlags::empty();
    if types & SOCK_NONBLOCK != 0 {
        nonblock = true;
        types &= !SOCK_NONBLOCK;
        flags |= OpenFlags::O_NONBLOCK;
    } 
    if types & SOCK_CLOEXEC != 0 {
        types &= !SOCK_CLOEXEC;
        flags |= OpenFlags::O_CLOEXEC;
    }
    let types = SocketType::try_from(types as i32)?;
    let _protocol_inner = Protocol::try_from(protocol)?;
    protocol_check(protocol as u8, types)?;
    let socket = socket::Socket::new(domain,types, nonblock, protocol as u8);
    let fd_info = FdInfo {
        file: Arc::new(socket),
        flags: flags.into(),
    };
    let task = current_task().unwrap();
    let fd = task.with_mut_fd_table(|table| table.install(fd_info))?;
    log::debug!("[sys_socket]socket types:{:?}, fd: {}", types,fd);
    Ok(fd as isize)
}
/// “assigning a name to a socket”
pub fn sys_bind(fd: usize, addr: usize, addr_len: usize) -> SysResult {
    log::debug!("[sys_bind] fd: {}, addr: {:#?}, addr_len: {}", fd, addr, addr_len);
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    if addr_len <= 3 {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    let local_addr = sockaddr_reader(addr, addr_len, task)?;
    log::debug!("[sys_bind] local_addr's port is: {}",unsafe {
        local_addr.ipv4
    });
    let socket_file = task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    log::debug!("[sys_bind] socket_file_type {:#?}, fd_type {:#?}", socket_file.sk_type, fd);
    let addr_family = SaFamily::try_from(unsafe { local_addr.family })?;
    if socket_file.domain != addr_family && socket_file.domain != SaFamily::Rds {
        return Err(SysError::EAFNOSUPPORT);
    }

    if socket_file.domain == SaFamily::Alg {
        socket_file.set_is_af_alg(true);
        let bind_addr = unsafe {local_addr.alg};
        bind_addr.check_alg()?;
        *socket_file.socket_af_alg.lock() = Some(bind_addr);
        let alg_type = AlgType::from_bytes(&bind_addr.salg_type)?;
        let alg_name = bind_addr.get_name()?;
        *socket_file.alg_instance.lock() = Some(AlgInstance::new_without_key(alg_type, alg_name.to_string()));
        return Ok(0);
    }
    socket_file.sk.bind(fd, local_addr)?;
    Ok(0)
}

/// Mark the stream socket referenced by the file descriptor `sockfd` as
/// passive. This socket will be used later to accept connections from other
/// (active) sockets
pub fn sys_listen(fd: usize, _backlog: usize) -> SysResult {
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    let current_task = current_task().unwrap();
    let socket_file = current_task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    socket_file.sk.listen()?;
    Ok(0)
}

/// Connect the active socket refrenced by the file descriptor `sockfd` to the
/// address specified by `addr`. The `addr` argument is a pointer to a
/// `sockaddr` structure that contains the address of the remote socket.
/// The `addrlen` argument specifies the size of this structure.
pub async fn sys_connect(fd: usize, addr: usize, addr_len: usize) -> SysResult {
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    let task = current_task().unwrap().clone();
    let remote_addr = sockaddr_reader(addr, addr_len, &task)?;
    log::debug!("[sys_connect] remote_addr is: {}",
        unsafe {
            remote_addr.ipv4
    });
    let socket_file = task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    log::debug!("[sys_connect] socket_file_type {:#?}", socket_file.sk_type);
    socket_file.sk.connect(remote_addr.into_endpoint()?).await?;
    // yield_now().await;
    Ok(0)
}

/// Accept a connection on the socket `sockfd` that is ready to be accepted.
/// The `addr` argument is a pointer to a `sockaddr` structure that will
/// hold the address of the peer socket, and `addrlen` is a pointer to
/// an integer that will hold the size of this structure.
///
/// The `sockfd` argument is a socket that has been created with the
/// `SOCK_STREAM` type, has been bound to a local address with `bind`,
/// and is listening for connections after a `listen` system call.
///
/// The `accept` system call is used on a socket that is listening for
/// incoming connections. It extracts the first connection request on
/// the queue of pending connections, creates a new socket for the
/// connection, and returns a new file descriptor referring to that
/// socket. The newly created socket is usually in the `ESTABLISHED`

pub async fn sys_accept(fd: usize, addr: usize, addr_len: usize) -> SysResult {
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| {
        table.get_file(fd)})?;
    if file.flags().contains(OpenFlags::O_PATH) {
        return Err(SysError::EBADF);
    }
    if !file.readable() && !file.writable() {
        return Err(SysError::EBADF);
    }
    let socket_file = file
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    if socket_file.domain == SaFamily::Alg {
        let res: Result<isize, SysError> = task.with_mut_fd_table(|table|{
            let new_socket = socket_file.accept_alg()?;
            let new_fd = table.alloc_fd()?;
            log::debug!("[accept_alg] new_fd: {}", new_fd);
            let inner_flags = socket_file.file_inner.flags.load();
            let fd_info = FdInfo {
                file: Arc::new(new_socket),
                flags: inner_flags.into(),
            };
            table.put_file(new_fd, fd_info)?;
            return Ok(new_fd as isize);
        });
        return res;
    }
    // moniter accept, allow sig_kill and sig_stop to interrupt
    task.set_interruptable();
    let old_mask = task.sig_manager.lock().blocked_sigs;
    task.set_wake_up_sigs(!old_mask);
    let accepted = socket_file.sk.accept().await;
    task.set_running();
    let accept_sk = accepted?;
    log::debug!("get accept correct");
    if addr != 0 {
        let peer_addr = SockAddr::from_endpoint(accept_sk.peer_addr()?);
        sockaddr_writer(task, addr, addr_len, peer_addr)?;
    }

    let accept_socket = Arc::new(socket::Socket::from_another(&socket_file, Sock::TCP(accept_sk)));
    let fd_info = FdInfo {
        file: accept_socket,
        flags: OpenFlags::empty().into(),
    };
    let new_fd = task.with_mut_fd_table(|table| table.install(fd_info))?;
    Ok(new_fd as isize)
}

/// A successful enqueue returns the scheduling decision. No fd-table
/// borrow survives a yield. On a miss, the usual path handles errors,
/// automatic binding, other address families and non-local traffic.
#[cfg(not(feature = "smp"))]
#[inline(never)]
pub(crate) fn try_local_datagram(
    task: &TaskControlBlock, fd: usize, buf: usize, len: usize, addr: usize, addr_len: usize,
) -> Option<bool> {
    if buf == 0 || (buf as isize) < 0 || !(1..=65507).contains(&len) {
        return None;
    }
    task.with_fd_table(|table| {
        let socket = table.get_file_ref(fd).ok()?.downcast_ref::<socket::Socket>()?;
        if socket.sk_type != SocketType::DGRAM || socket.domain != SaFamily::AfInet {
            return None;
        }
        let Sock::UDP(udp) = &socket.sk else { return None; };
        if addr == 0 && len >= 5 * PAGE_SIZE {
            if let Some((_, must_yield)) = udp.transfer_datagram(task, buf, len, true) {
                return Some(must_yield);
            }
        }
        let mut vm = task.get_vm_space().lock();
        let src = UserSliceRaw::new(buf as *mut u8, len).ensure_read(&mut vm)?;
        if addr == 0 {
            drop(vm);
            return udp.try_connected_write(src.to_ref());
        }
        if addr_len < mem::size_of::<SockAddrIn4>() || addr % mem::align_of::<SockAddrIn4>() != 0 {
            return None;
        }
        let to = *UserPtrRaw::new(addr as *const SockAddrIn4).ensure_read(&mut vm)?.to_ref();
        drop(vm);
        if to.sin_family != SaFamily::AfInet as u16 { return None; }
        udp.try_bound_write(to.into(), src.to_ref())
    })
}

/// Synchronous zero-future fast-path for non-blocking / immediately-ready loopback `send`/`sendto`.
pub fn try_sync_sendto(
    fd: usize,
    buf: usize,
    len: usize,
    _flags: usize,
    addr: usize,
    _addr_len: usize,
) -> Option<SysResult> {
    if (fd as isize) < 0 {
        return Some(Err(SysError::EBADF));
    }
    if (buf as isize) < 0 || (buf == 0 && len != 0) || addr != 0 {
        return None;
    }
    let task = current_task().unwrap();
    let socket_file = match task.with_fd_table(|table| table.get_file(fd)) {
        Ok(file) => match file.downcast_arc::<socket::Socket>() {
            Ok(s) => s,
            Err(_) => return Some(Err(SysError::ENOTSOCK)),
        },
        Err(e) => return Some(Err(e)),
    };
    if socket_file.sk_type != SocketType::STREAM {
        return None;
    }
    let Sock::TCP(tcp) = &socket_file.sk else {
        return None;
    };
    if !tcp.is_loopback() {
        return None;
    }
    let Some(buf_slice) = UserSliceRaw::new(buf as *mut u8, len)
        .ensure_read(&mut task.get_vm_space().lock())
    else {
        return Some(Err(SysError::EFAULT));
    };
    let dontwait = _flags & MsgFlags::MSG_DONTWAIT.bits() as usize != 0;
    let res = tcp.try_loopback_send(buf_slice.to_ref(), dontwait)?;
    if !matches!(res, Err(SysError::EAGAIN)) || dontwait || tcp.nonblock() {
        Some(res.map(|bytes| bytes as isize))
    } else {
        None
    }
}

/// Synchronous zero-future fast-path for immediately-ready loopback TCP & UDP `recv`/`recvfrom`.
pub fn try_sync_recvfrom(
    sockfd: usize,
    buf: usize,
    len: usize,
    _flags: usize,
    addr: usize,
    addrlen: usize,
) -> Option<SysResult> {
    if (sockfd as isize) < 0 {
        return Some(Err(SysError::EBADF));
    }
    let cap = len.min(256 * 1024);
    if cap == 0 || buf == 0 {
        return None;
    }
    let task = current_task().unwrap();
    let socket_file = match task.with_fd_table(|table| table.get_file(sockfd)) {
        Ok(file) => match file.downcast_arc::<socket::Socket>() {
            Ok(s) => s,
            Err(_) => return Some(Err(SysError::ENOTSOCK)),
        },
        Err(e) => return Some(Err(e)),
    };
    match &socket_file.sk {
        Sock::TCP(tcp) if tcp.is_loopback() => {
            let dontwait = _flags & MsgFlags::MSG_DONTWAIT.bits() as usize != 0;
            let (avail, remote_endpoint) = match tcp.poll_loopback_readable() {
                Some(Ok(v)) => v,
                Some(Err(e)) => return Some(Err(e)),
                None if dontwait => return Some(Err(SysError::EAGAIN)),
                None => return None,
            };
            if addr != 0 {
                if let Err(e) = sockaddr_writer(&task, addr, addrlen, SockAddr::from_endpoint(remote_endpoint)) {
                    return Some(Err(e));
                }
            }
            if avail == 0 {
                return Some(Ok(0));
            }
            let to_read = avail.min(cap);
            let Some(out) = UserSliceRaw::new(buf as *mut u8, to_read)
                .ensure_write(&mut task.get_vm_space().lock())
            else {
                return Some(Err(SysError::EFAULT));
            };
            match tcp.try_loopback_recv(out.to_mut())? {
                Ok((bytes, _)) => Some(Ok(bytes as isize)),
                Err(SysError::EAGAIN) if !dontwait && !tcp.nonblock() => None,
                Err(e) => Some(Err(e)),
            }
        }
        Sock::UDP(udp) => {
            let size = udp.loopback_datagram_len().filter(|&n| n > 0)?;
            let out = UserSliceRaw::new(buf as *mut u8, cap.min(size))
                .ensure_write(&mut task.get_vm_space().lock())?;
            let (bytes, remote_endpoint) = udp.try_loopback_recv(out.to_mut(), cap)?;
            if addr != 0 {
                if let Err(e) = sockaddr_writer(&task, addr, addrlen, SockAddr::from_endpoint(remote_endpoint)) {
                    return Some(Err(e));
                }
            }
            Some(Ok(bytes as isize))
        }
        _ => None,
    }
}

/// The system calls send(), sendto(), and sendmsg() are used to
/// transmit a message to another socket.
pub async fn sys_sendto(
    fd: usize,
    buf: usize,
    len: usize,
    _flags: usize,
    addr: usize,
    addr_len: usize,
)-> SysResult {
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    if (buf as isize) < 0 || (buf == 0 && len != 0) {
        return Err(SysError::EFAULT);
    }
    log::debug!("addr is {}, addr_len is {}", addr, addr_len);
    let task = current_task().unwrap().clone();
    let socket_file = task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    let remote = match socket_file.sk_type {
        SocketType::DGRAM if len > 65507 => return Err(SysError::EMSGSIZE),
        SocketType::DGRAM | SocketType::RAW if addr != 0 => {
            Some(sockaddr_reader(addr, addr_len, &task)?.into_endpoint()?)
        }
        SocketType::STREAM if addr != 0 => return Err(SysError::EISCONN),
        SocketType::DGRAM | SocketType::RAW | SocketType::STREAM => None,
        _ => return Err(SysError::EAFNOSUPPORT),
    };
    let dontwait = _flags & MsgFlags::MSG_DONTWAIT.bits() as usize != 0;
    if let Sock::UDP(udp) = &socket_file.sk {
        let peer = match remote {
            Some(peer) => peer,
            None => udp.peer_addr()?,
        };
        // Automatic binding and local delivery need no suspend point.
        // Only a NIC send can block with outstanding data. Snapshot that
        // datagram under the VM lock, then release the mapping and lock.
        let packet = {
            let mut vm = task.get_vm_space().lock();
            let src = UserSliceRaw::new(buf as *const u8, len)
                .ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
            let data: &[u8] = if len == 0 { &[] } else { src.to_ref() };
            match udp.start_send_to(data, peer)? {
                Some(must_yield) => Err(must_yield),
                None => Ok(data.to_vec()),
            }
        };
        let packet = match packet {
            Ok(data) => data,
            Err(must_yield) => {
                if must_yield { yield_now().await; }
                return Ok(len as isize);
            }
        };
        task.set_interruptable();
        let result = udp.send_via_nic(&packet, peer, dontwait).await;
        task.set_running();
        return result.map(|n| n as isize);
    }
    let buf_slice = UserSliceRaw::new(buf as *mut u8, len)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    if socket_file.sk_type == SocketType::STREAM && addr == 0 {
        if let Sock::TCP(tcp) = &socket_file.sk {
            if let Some(res) = tcp.try_loopback_send(buf_slice.to_ref(), dontwait) {
                if !matches!(res, Err(SysError::EAGAIN)) || dontwait || tcp.nonblock() {
                    return res.map(|bytes| bytes as isize);
                }
                // Flags outside the direct trap path also use the same
                // interruptible backpressure wait on a local stream.
                #[cfg(not(feature = "smp"))]
                return super::StreamIo::SocketWrite(socket_file, buf, len).resume().await;
            }
        }
    }
    task.set_interruptable();
    let result = socket_file.sk.send_flags(buf_slice.to_ref(), remote, dontwait).await;
    task.set_running();
    result.map(|bytes| bytes as isize)
}

// Safety: only the resident trap vectors supply this pointer, derived
// from the kernel-owned trap frame. No lookup through the current task
// is necessary until a new descriptor or a new mapping needs validation.
#[unsafe(no_mangle)]
unsafe extern "C" fn __alpha_resident_socket(fd: usize, buf: usize, len: usize, flags: usize,
    nr: usize, recipe: *mut hal::trap::Repeat, addr: usize, alen: usize) -> isize
{
    #[cfg(feature = "smp")]
    { let _ = (fd, buf, len, flags, nr, recipe, addr, alen); -1 }
    #[cfg(not(feature = "smp"))]
    {
        let hint = unsafe { &mut *recipe };
        if hint.kind != hal::trap::Repeat::LOCAL_IO || !matches!(nr, 206 | 207) { return -1; }
        resident_socket_io(fd, buf, len, flags, nr == 206, addr, alen, &mut hint.data)
            .unwrap_or(-1)
    }
}

// UP resident vector only. A socket borrow and two direction-specific
// sets of verified pages expire together at the next full trap. A
// waiter, backpressure, resize or page fault must still miss before
// committing any bytes.
#[cfg(not(feature = "smp"))]
fn resident_socket_io(fd: usize, buf: usize, len: usize,
    flags: usize, send: bool, addr: usize, alen: usize, proof: &mut [usize; 16]) -> Option<isize>
{
    if len == 0 || len > PAGE_SIZE || !(flags == 0 || send && flags == 0x4000) {
        return None;
    }
    let i = if send { 0 } else { 2 };
    // Verified bounds are inclusive. Subtract only after checking the
    // upper bound so an overflowing user pointer cannot wrap into range.
    let start = proof[i];
    let last = proof[i + 1];
    if start == 0 || buf < start || buf > last || len - 1 > last - buf {
        if !current_task()?.get_vm_space().lock().resident_socket_span(buf, len, !send) { return None; }
        // A rotating buffer can move within a page or enter the next
        // one. Merge touching ranges only, never bridge an unchecked page.
        // Keep zero as an invalid address even for a mapped first page.
        let lo = (buf & !(PAGE_SIZE - 1)).max(1);
        let hi = (buf + len - 1) | (PAGE_SIZE - 1);
        if start != 0 && lo <= last + 1 && start <= hi + 1 {
            proof[i] = start.min(lo);
            proof[i + 1] = last.max(hi);
        } else {
            proof[i] = lo;
            proof[i + 1] = hi;
        }
    }
    if proof[4] == 0 || proof[5] != fd {
        let table = current_task()?.fd_table.lock();
        let socket = table.get_file_ref(fd).ok()?.downcast_ref::<socket::Socket>()?;
        if socket.domain != SaFamily::AfInet || !matches!((&socket.sk, socket.sk_type),
            (Sock::TCP(_), SocketType::STREAM) | (Sock::UDP(_), SocketType::DGRAM))
        { return None; }
        proof[4] = &socket.sk as *const Sock as usize;
        proof[5] = fd;
    }
    // SAFETY: the descriptor retains the socket. LOCAL_IO only accepts
    // sendto/recvfrom, without close, fd replacement, VM edits, task
    // switch or interrupt. The enum tag comes from the live socket,
    // never user input. Recheck peer, waiters and queue on every call.
    let endpoint = unsafe { &*(proof[4] as *const Sock) };
    let ptr = buf;
    if let Sock::TCP(tcp) = endpoint {
        if addr != 0 { return None; }
        return unsafe { tcp.resident_bytes(ptr, len, send) }.map(|n| n as isize);
    }
    let Sock::UDP(udp) = endpoint else { return None; };
    if send {
        let to = if addr == 0 { None } else {
            if alen < size_of::<SockAddrIn4>() || addr % mem::align_of::<SockAddrIn4>() != 0 {
                return None;
            }
            // Address bytes are mutable. Only reuse the translation
            // on this uninterrupted vector. Always re-read the port,
            // family and host from the live sockaddr.
            let raw = if proof[6] == addr { proof[7] } else {
                let raw = current_task()?.get_vm_space().lock()
                    .resident_buffer(addr, size_of::<SockAddrIn4>(), false)?;
                proof[6] = addr;
                proof[7] = raw;
                raw
            };
            let name = unsafe { (raw as *const SockAddrIn4).read() };
            if name.sin_family != SaFamily::AfInet as u16
                || name.sin_addr != Ipv4Address::new(127, 0, 0, 1) { return None; }
            Some(name.sin_port)
        };
        let data = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
        return udp.append_resident(to, data).map(|n| n as isize);
    }
    if addr == 0 || (proof[8] == addr && proof[9] == alen) {
        let output = (addr != 0).then_some((proof[10], proof[11]));
        return copy_resident_udp(udp, ptr, len, output);
    }
    let vm = current_task()?.get_vm_space().lock();
    pop_resident_udp(&vm, udp, ptr, len, addr, alen, Some(proof))
}

// The resident trap and a just-woken UDP reader can both drain a
// preallocated packet in a single queue acquisition. All output
// translations must survive until the copy. A waking reader holds
// the VM lock throughout. None never consumes a packet or writes.
#[cfg(not(feature = "smp"))]
#[inline]
fn pop_resident_udp(vm: &crate::mm::UserVmSpace, udp: &crate::net::udp::UdpSocket,
    ptr: usize, len: usize, addr: usize, alen: usize, proof: Option<&mut [usize; 16]>) -> Option<isize>
{
    // Validate both output windows before dequeue. Reload socklen
    // *after* the payload, so physical aliases observe the same order
    // as receive_local_datagram. No Rust slice spans two output writes.
    let output = if addr == 0 { None } else {
        let lookup = || {
            let count = vm.resident_length(alen)?;
            let size = size_of::<SockAddrIn4>();
            let name = if (addr ^ alen) < PAGE_SIZE && addr % PAGE_SIZE <= PAGE_SIZE - size {
                (count & !(PAGE_SIZE - 1)) | (addr % PAGE_SIZE)
            } else {
                vm.resident_buffer(addr, size, true)?
            };
            Some((name, count))
        };
        let (name, count) = lookup()?;
        if let Some(cache) = proof {
            cache[8] = addr;
            cache[9] = alen;
            cache[10] = name;
            cache[11] = count;
        }
        Some((name, count))
    };
    copy_resident_udp(udp, ptr, len, output)
}

// The masked UP entry also reaches this point with already verified
// translations. Only addresses are cached, never socklen or payload.
#[cfg(not(feature = "smp"))]
#[inline]
fn copy_resident_udp(udp: &crate::net::udp::UdpSocket, ptr: usize, len: usize,
    output: Option<(usize, usize)>) -> Option<isize>
{
    let (n, source) = udp.pop_resident(unsafe {
        core::slice::from_raw_parts_mut(ptr as *mut u8, len)
    })?;
    if let Some((name, count)) = output {
        // Payload and socklen can also alias through distinct mappings.
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
        // Every local inbox entry carries an IPv4 source. Write address
        // and actual length sequentially, including when they alias.
        unsafe {
            let address = SockAddrIn4 {
                sin_family: SaFamily::AfInet as u16, sin_port: source,
                sin_addr: Ipv4Address::new(127, 0, 0, 1), sin_zero: [0; 8],
            };
            let size = size_of::<SockAddrIn4>();
            let n = (count as *const u32).read() as usize;
            if n >= size {
                (name as *mut SockAddrIn4).write_unaligned(address);
            } else {
                core::ptr::copy_nonoverlapping((&address as *const SockAddrIn4).cast::<u8>(),
                    name as *mut u8, n);
            }
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
            (count as *mut u32).write(size as u32);
        }
    }
    Some(n as isize)
}

/// Single-core local I/O, including recvfrom with a source address. None must not have
/// consumed or enqueued anything. Keep the original open socket if the
/// caller has to sleep. Do not retain a userspace borrow across a wait.
#[cfg(not(feature = "smp"))]
pub(crate) fn local_socket_io(task: &Arc<TaskControlBlock>, fd: usize, ptr: usize, len: usize,
    send: bool, name: usize, namelen: usize) -> Option<core::ops::ControlFlow<SysResult, super::StreamIo>>
{
    use core::ops::ControlFlow::{Break, Continue};
    if ptr == 0 || len == 0 || name != 0 && send { return None; }
    task.with_fd_table(|table| {
        let file = table.get_file_ref(fd).ok()?;
        let f = file.downcast_ref::<socket::Socket>()?;
        if f.domain != SaFamily::AfInet { return None; }
        if let Sock::UDP(udp) = &f.sk {
            if f.sk_type != SocketType::DGRAM { return None; }
            let cap = len.min(256 * 1024);
            if name == 0 && cap >= 5 * PAGE_SIZE {
                if let Some((n, yield_now)) = udp.transfer_datagram(task, ptr, cap, send) {
                    return Some(if yield_now {
                        Continue(super::StreamIo::Sent(n))
                    } else { Break(Ok(n as isize)) });
                }
            }
            if send {
                if len > 65507 { return None; }
                let src = UserSliceRaw::new(ptr as *const u8, len)
                    .ensure_read(&mut task.get_vm_space().lock())?;
                return Some(if udp.try_connected_write(src.to_ref())? {
                    Continue(super::StreamIo::Sent(len))
                } else { Break(Ok(len as isize)) });
            }
            let size = match udp.peek_or_wait(task.waker_ref().as_ref()?) {
                Some(0) => return None,
                Some(n) => n.min(cap),
                None => {
                    let socket = file.clone().downcast_arc::<socket::Socket>().ok()?;
                    return Some(Continue(super::StreamIo::Datagram(socket, ptr, cap, name, namelen)));
                }
            };
            return receive_local_datagram(task, udp, ptr, size, cap, name, namelen).map(Break);
        }
        if name != 0 { return None; }
        let Sock::TCP(tcp) = &f.sk else { return None; };
        if f.sk_type != SocketType::STREAM || !tcp.is_loopback() { return None; }
        if !send {
            let cap = len.min(256 * 1024);
            let waiting = !tcp.nonblock() && tcp.get_timeout().is_none();
            let reader = if waiting { Some(task.waker_ref().as_ref()?) } else { None };
            let avail = match tcp.local_read_length(reader) {
                Ok(n) => n,
                Err(SysError::EAGAIN) if !tcp.nonblock() => {
                    if !waiting { return None; }
                    return Some(Continue(super::StreamIo::SocketRead(file.clone(), ptr, cap)));
                }
                Err(e) => return Some(Break(Err(e))),
            };
            return Some(Break(read_local_stream(task, tcp, ptr, cap.min(avail))));
        }
        if let Some(n) = local_stream_pages(task, tcp, ptr, len, true) {
            return Some(Break(Ok(n as isize)));
        }
        let src = UserSliceRaw::new(ptr as *const u8, len)
            .ensure_read(&mut task.get_vm_space().lock())?;
        let mut cx = core::task::Context::from_waker(task.waker_ref().as_ref()?);
        match tcp.poll_loopback_write(&mut cx, src.to_ref()) {
            core::task::Poll::Pending =>
                Some(Continue(super::StreamIo::SocketWrite(file.clone(), ptr, len))),
            core::task::Poll::Ready(r) => Some(Break(r.map(|n| n as isize))),
        }
    })
}

#[cfg(not(feature = "smp"))]
#[inline]
fn local_stream_pages(task: &TaskControlBlock, tcp: &TcpSocket, ptr: usize, size: usize,
    send: bool) -> Option<usize> {
    use hal::constant::{Constant, ConstantsHal};
    if size < 4 * PAGE_SIZE || (ptr | size) & (PAGE_SIZE - 1) != 0
        || ptr >= Constant::USER_ADDR_SPACE.end || size > Constant::USER_ADDR_SPACE.end - ptr
        || Arc::strong_count(task.get_vm_space()) != 1
    {
        return None;
    }
    tcp.try_stream_pages(&mut task.get_vm_space().lock(), ptr, size, send)
}

#[cfg(not(feature = "smp"))]
#[inline]
fn read_local_stream(task: &TaskControlBlock, tcp: &TcpSocket, ptr: usize, size: usize) -> SysResult {
    if size == 0 { return Ok(0); }
    if let Some(n) = local_stream_pages(task, tcp, ptr, size, false) {
        return Ok(n as isize);
    }
    // Only the bytes returned by recv() must be writable. Validate
    // against the current mapping even if this thread slept previously.
    let dst = UserSliceRaw::new(ptr as *mut u8, size)
        .ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
    tcp.local_read_bytes(dst.to_mut()).map(|n| n as isize)
}

// Pending means no bytes reached the peer. Revalidate the entire range
// on every attempt, including the first one that registers the waker.
// A sibling may have unmapped it or replaced the fd since the last poll.
#[cfg(not(feature = "smp"))]
pub(super) fn poll_local_send(file: &dyn File, ptr: usize, len: usize,
    cx: &mut core::task::Context<'_>) -> core::task::Poll<SysResult> {
    use core::task::Poll;
    let Some(socket::Socket { sk: Sock::TCP(tcp), .. }) = file.downcast_ref::<socket::Socket>()
        else { return Poll::Ready(Err(SysError::ENOTSOCK)); };
    let task = current_task().unwrap();
    if let Some(n) = local_stream_pages(task, tcp, ptr, len, true) {
        return Poll::Ready(Ok(n as isize));
    }
    let src = UserSliceRaw::new(ptr as *const u8, len)
        .ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
    tcp.poll_loopback_write(cx, src.to_ref()).map(|r| r.map(|n| n as isize))
}

#[cfg(not(feature = "smp"))]
pub(super) fn poll_local_recv(file: &dyn File, ptr: usize, cap: usize,
    waker: &core::task::Waker) -> core::task::Poll<SysResult> {
    use core::task::Poll;
    let Some(socket::Socket { sk: Sock::TCP(tcp), .. }) = file.downcast_ref::<socket::Socket>()
        else { return Poll::Ready(Err(SysError::ENOTSOCK)); };
    let task = current_task().unwrap();
    // After a wake, drain an ordinary byte ring under one pair lock.
    // Never fault in the unused suffix of a short read. A miss (including
    // a waiting writer) leaves the queue untouched for the normal path.
    if cap != 0 && cap <= PAGE_SIZE {
        let mut vm = task.get_vm_space().lock();
        if vm.resident_socket_span(ptr, cap, true) {
            // SAFETY: this UP task owns the current address space. The
            // VM lock pins the freshly checked writable range through
            // the copy, and resident_bytes cannot fault or wake a peer.
            if let Some(n) = unsafe { tcp.resident_bytes(ptr, cap, false) } {
                return Poll::Ready(Ok(n as isize));
            }
        }
    }
    match tcp.local_read_length(Some(waker)) {
        Ok(n) => Poll::Ready(read_local_stream(task, tcp, ptr, n.min(cap))),
        Err(SysError::EAGAIN) if !tcp.nonblock() => Poll::Pending,
        Err(e) => Poll::Ready(Err(e)),
    }
}

/// The recvfrom() function shall receive a message from a connection-
/// mode or connectionless-mode socket. It is normally used with
/// connectionless-mode sockets because it permits the application to
/// retrieve the source address of received data.
pub async fn sys_recvfrom(
    sockfd: usize,
    buf: usize,
    len: usize,
    _flags: usize,
    addr: usize,
    addrlen: usize,
) -> SysResult {
    if (sockfd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    log::debug!("sys_recvfrom sockfd: {}, buf: {:#x}, len: {}, flags: {:#x}, addr: {:#x}, addrlen: {}", sockfd, buf, len, _flags, addr, addrlen);
    let task = current_task().unwrap().clone();
    let socket_file = task.with_fd_table(|table| {
        table.get_file(sockfd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    let cap = len.min(256 * 1024);
    // Fast-path 1: zero-copy recv for loopback TCP (eliminates 128-256 KiB Vec alloc/zero/double-copy).
    if let Sock::TCP(tcp) = &socket_file.sk {
        if tcp.is_loopback() {
            if cap == 0 { return Ok(0); }
            let dontwait = _flags & MsgFlags::MSG_DONTWAIT.bits() as usize != 0;
            loop {
                let ready = if dontwait {
                    tcp.poll_loopback_readable().ok_or(SysError::EAGAIN)?
                } else {
                    task.set_interruptable();
                    let result = tcp.wait_loopback_readable().await.unwrap();
                    task.set_running();
                    result
                };
                let (avail, remote_endpoint) = ready?;
                if avail == 0 {
                    if addr != 0 {
                        sockaddr_writer(&task, addr, addrlen, SockAddr::from_endpoint(remote_endpoint))?;
                    }
                    return Ok(0);
                }
                if addr != 0 {
                    sockaddr_writer(&task, addr, addrlen, SockAddr::from_endpoint(remote_endpoint))?;
                }
                let to_read = avail.min(cap);
                let out = UserSliceRaw::new(buf as *mut u8, to_read)
                    .ensure_write(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?;
                match tcp.try_loopback_recv(out.to_mut()).unwrap() {
                    Ok((bytes, _)) => return Ok(bytes as isize),
                    Err(SysError::EAGAIN) if !dontwait && !tcp.nonblock() => continue,
                    Err(e) => return Err(e),
                }
            }
        }
    }
    // Keep the original socket, but defer importing the user buffer until
    // the actual packet length is known. A spurious wake, a competing
    // reader, an external packet or shutdown falls back to recv_flags.
    if let Sock::UDP(udp) = &socket_file.sk {
        #[cfg(not(feature = "smp"))]
        if _flags == 0 && cap != 0 && buf != 0 && udp.loopback_datagram_len().is_none() {
            task.set_interruptable();
            let waited = udp.wait_local_packet().await;
            task.set_running();
            waited?;
            if addr == 0 && cap >= 5 * PAGE_SIZE {
                if let Some((n, _)) = udp.transfer_datagram(&task, buf, cap, false) {
                    return Ok(n as isize);
                }
            }
        }
        if let Some(size) = udp.loopback_datagram_len().filter(|&n| n > 0 && cap > 0 && buf != 0) {
            let out = UserSliceRaw::new(buf as *mut u8, cap.min(size))
                .ensure_write(&mut task.get_vm_space().lock());
            if let Some(out) = out {
                if let Some((bytes, remote_endpoint)) = udp.try_loopback_recv(out.to_mut(), cap) {
                    if addr != 0 {
                        sockaddr_writer(&task, addr, addrlen, SockAddr::from_endpoint(remote_endpoint))?;
                    }
                    return Ok(bytes as isize);
                }
            }
        }
    }
    recv_buffered(socket_file, buf, cap, _flags, addr, addrlen).await
}

#[cfg(not(feature = "smp"))]
pub(super) fn take_datagram(socket: &socket::Socket, ptr: usize, cap: usize, name: usize, namelen: usize) -> Option<SysResult> {
    let Sock::UDP(udp) = &socket.sk else { return Some(Err(SysError::ENOTSOCK)); };
    let task = current_task().unwrap();
    if name == 0 && cap >= 5 * PAGE_SIZE {
        if let Some((bytes, _)) = udp.transfer_datagram(task, ptr, cap, false) {
            return Some(Ok(bytes as isize));
        }
    }
    if cap <= PAGE_SIZE && cap != 0 {
        // Address-space or permission changes while blocked are checked
        // here, including a fork that left this destination COW-only.
        let mut vm = task.get_vm_space().lock();
        if vm.resident_socket_span(ptr, cap, true) {
            if let Some(n) = pop_resident_udp(&vm, udp, ptr, cap, name, namelen, None) {
                return Some(Ok(n));
            }
        }
    }
    let size = udp.loopback_datagram_len()?.min(cap);
    receive_local_datagram(task, udp, ptr, size, cap, name, namelen)
}

// An IPv4 loopback source can be written under the same VM lock as
// the payload. Keep the Linux order when the two outputs overlap:
// payload, address up to the supplied length, then actual length.
#[cfg(not(feature = "smp"))]
fn receive_local_datagram(task: &TaskControlBlock, udp: &crate::net::udp::UdpSocket,
    ptr: usize, size: usize, cap: usize, name: usize, namelen: usize) -> Option<SysResult>
{
    if size == 0 { return None; }
    let mut vm = task.get_vm_space().lock();
    let Some(out) = UserSliceRaw::new(ptr as *mut u8, size).ensure_write(&mut vm) else {
        return Some(Err(SysError::EFAULT));
    };
    let (bytes, peer) = udp.try_loopback_recv(out.to_mut(), cap)?;
    drop(out);
    if name != 0 {
        // No fall-through after consuming the datagram. Use byte
        // slices so even an unaligned socklen_t is well-defined.
        let address = SockAddrIn4::from(peer);
        let Some(raw) = UserSliceRaw::new(namelen as *const u8, 4).ensure_read(&mut vm)
            else { return Some(Err(SysError::EFAULT)); };
        let limit = u32::from_ne_bytes(raw.to_ref().try_into().unwrap()) as usize;
        drop(raw);
        let Some(length) = UserSliceRaw::new(namelen as *mut u8, 4).ensure_write(&mut vm)
            else { return Some(Err(SysError::EFAULT)); };
        let actual = size_of::<SockAddrIn4>();
        let n = limit.min(actual);
        if n > 0 {
            let Some(dst) = UserSliceRaw::new(name as *mut u8, n).ensure_write(&mut vm)
                else { return Some(Err(SysError::EFAULT)); };
            // The IPv4 structure initializes all 16 bytes, including sin_zero.
            let bytes = unsafe { core::slice::from_raw_parts((&address as *const SockAddrIn4).cast::<u8>(), n) };
            dst.to_mut().copy_from_slice(bytes);
        }
        length.to_mut().copy_from_slice(&(actual as u32).to_ne_bytes());
    }
    Some(Ok(bytes as isize))
}

#[cfg(not(feature = "smp"))]
pub(crate) async fn resume_datagram(socket: Arc<socket::Socket>, ptr: usize, cap: usize, name: usize, namelen: usize) -> SysResult {
    if let Some(result) = take_datagram(&socket, ptr, cap, name, namelen) { return result; }
    // External readiness, a competing reader and zero-length datagrams
    // must all retain the original socket and normal recv_flags semantics.
    recv_buffered(socket, ptr, cap, 0, name, namelen).await
}

async fn recv_buffered(socket_file: Arc<socket::Socket>, buf: usize, cap: usize,
    _flags: usize, addr: usize, addrlen: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let dontwait = _flags & MsgFlags::MSG_DONTWAIT.bits() as usize != 0;
    // Fast-path 3: compact stack buffer for small recvs (TCP_RR / UDP_RR / control),
    // avoiding heap alloc without bloating the async syscall future.
    if cap <= 256 {
        let mut stack_buf = [0u8; 256];
        task.set_interruptable();
        let received = socket_file.sk.recv_flags(&mut stack_buf[..cap], dontwait).await;
        task.set_running();
        let (bytes, remote_endpoint) = received?;
        if addr != 0 {
            sockaddr_writer(&task, addr, addrlen, SockAddr::from_endpoint(remote_endpoint))?;
        }
        if bytes != 0 {
            let out = UserSliceRaw::new(buf as *mut u8, bytes)
                .ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
            crate::utils::fast_copy(out.to_mut(), &stack_buf[..bytes]);
        }
        return Ok(bytes as isize);
    }
    // Buffer the message until all socket waits and address writes finish.
    // User-address validation and the copy use the current mapping after the wait.
    let mut data = vec![0; cap];
    task.set_interruptable();
    let received = socket_file.sk.recv_flags(&mut data, dontwait).await;
    task.set_running();
    let (bytes, remote_endpoint) = received?;
    if addr != 0 {
        sockaddr_writer(&task, addr, addrlen, SockAddr::from_endpoint(remote_endpoint))?;
    }
    if bytes != 0 {
        let out = UserSliceRaw::new(buf as *mut u8, bytes)
            .ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
        crate::utils::fast_copy(out.to_mut(), &data[..bytes]);
    }
    Ok(bytes as isize)
}
/// Returns the local address of the Socket corresponding to `sockfd`.
pub fn sys_getsockname(fd: usize, addr: usize, addr_len: usize) -> SysResult {
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    if addr == 0 {
        return Err(SysError::EFAULT);
    }
    log::debug!("sys_getsockname fd: {}, addr: {:#x}, addr_len: {}", fd, addr, addr_len);
    let task = current_task().unwrap();
    let socket_file = task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    let local_addr = socket_file.sk.local_addr()?;
    // log::info!("Get local address of socket: {:?}", local_addr);
    // write to pointer
    sockaddr_writer(&task, addr, addr_len, local_addr)?;
    Ok(0)
}

/// returns the peer address of the socket corresponding to the file descriptor `sockfd`
pub fn sys_getpeername(fd: usize, addr: usize, addr_len: usize) -> SysResult {
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    let task = current_task().unwrap();
    let socket_file = task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    let peer_addr = socket_file.sk.peer_addr()?;
    log::debug!("Get peer address of socket: {:?}", peer_addr);
    // write to pointer
    sockaddr_writer(task,addr, addr_len, peer_addr)?;
    Ok(0)
}
#[allow(missing_docs)]
#[repr(usize)]
pub enum SocketLevel {
    /// Dummy protocol for TCP
    IpprotoIp = 0,
    /// S
    SolSocket = 1,
    IpprotoTcp = 6,
    /// IPv6-in-IPv4 tunnelling
    IpprotoIpv6 = 41,
    /// Packet sockets
    SolPacket = 263,
    /// set alg key
    SolAlg = 279,
}

///为每个level建立一个配置enum
#[repr(usize)]
#[allow(non_camel_case_types)]
pub enum IpOption {
    //设置多播数据的发送出口网络接口,设置多播接口中从哪个接口发送对应数据包
    IP_MULTICAST_IF = 32,
    //设置多播数据包的生存时间（TTL），控制其传播范围
    IP_MULTICAST_TTL = 33,
    ///控制多播数据的本地环回
    /// 启用（1）：发送的多播数据会被同一主机上的接收套接字收到。
    /// 禁用（0）：发送的数据不环回，仅其他主机接收。
    IP_MULTICAST_LOOP = 34,
    ///加入一个多播组，开始接收发送到该组地址的数据
    IP_ADD_MEMBERSHIP = 35,
    IP_PKTINFO = 11,
    MCAST_JOIN_GROUP = 42,
    MCAST_LEAVE_GROUP = 45,
}

impl TryFrom<usize> for IpOption {
    type Error = SysError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        match value {
            32 => Ok(IpOption::IP_MULTICAST_IF),
            33 => Ok(IpOption::IP_MULTICAST_TTL),
            34 => Ok(IpOption::IP_MULTICAST_LOOP),
            35 => Ok(IpOption::IP_ADD_MEMBERSHIP),
            11 => Ok(IpOption::IP_PKTINFO),
            42 => Ok(IpOption::MCAST_JOIN_GROUP),
            45 => Ok(IpOption::MCAST_LEAVE_GROUP),
            _ => Err(SysError::EINVAL),
        }
    }
}

impl IpOption {
    pub fn set(&self, socket: &crate::net::socket::Socket, opt: &[u8]) -> SockResult<isize> {
        match self {
            IpOption::IP_MULTICAST_IF | IpOption::MCAST_JOIN_GROUP => {
                Ok(0)
            }
            IpOption::MCAST_LEAVE_GROUP => {
                return Err(SysError::EADDRNOTAVAIL);
            }
            IpOption::IP_MULTICAST_TTL => {
                if opt.is_empty() {
                    return Err(SysError::EINVAL);
                }
                match &socket.sk {
                    Sock::UDP(udp) => {
                        let ttl = opt[0];
                        udp.set_ttl(ttl);
                        Ok(0)
                    }
                    _ => Err(SysError::EINVAL)
                }
            }
            IpOption::IP_MULTICAST_LOOP => Ok(0),
            IpOption::IP_ADD_MEMBERSHIP => {
                // let multicast_addr = IpAddress::Ipv4(Ipv4Address::new(opt[0], opt[1], opt[2], opt[3]));
                // let interface_addr = IpAddress::Ipv4(Ipv4Address::new(opt[4], opt[5], opt[6], opt[7]));
                // todo: add_membership
                Ok(0)
            }
            _ => {Ok(0)}
        }
    }
}
impl TryFrom<usize> for SocketLevel {
    type Error = SysError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(SocketLevel::IpprotoIp),
            1 => Ok(SocketLevel::SolSocket),
            6 => Ok(SocketLevel::IpprotoTcp),
            41 => Ok(SocketLevel::IpprotoIpv6),
            263 => Ok(SocketLevel::SolPacket),
            279 => Ok(SocketLevel::SolAlg),
            _ => Err(SysError::EINVAL),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[allow(missing_docs)]
pub enum SocketOption {
    DEBUG = 1,
    REUSEADDR = 2,
    TYPE = 3,
    ERROR = 4,
    DONTROUTE = 5,
    BROADCAST = 6,
    SNDBUF = 7,
    RCVBUF = 8,
    KEEPALIVE = 9,
    OOBINLINE = 10,
    NoCheck = 11,
    PRIORITY = 12,
    LINGER = 13,
    BSDCOMPAT = 14,
    REUSEPORT = 15,
    PASSCRED = 16,
    PEERCRED = 17,
    RCVLOWAT = 18,
    SNDLOWAT = 19,
    RcvtimeoOld = 20,
    SndtimeoOld = 21,
    SecurityAuthentication = 22,
    SecurityEncryptionTransport = 23,
    SecurityEncryptionNetwork = 24,
    BINDTODEVICE = 25,
    AttachFilter = 26,
    DetachFilter = 27,
    SNDBUFFORCE = 32,
    RCVBUFFORCE = 33,
    SO_ATTACH_BPF =  50,
}

impl TryFrom<usize> for SocketOption {
    type Error = SysError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(SocketOption::DEBUG),
            2 => Ok(SocketOption::REUSEADDR),
            3 => Ok(SocketOption::TYPE),
            4 => Ok(SocketOption::ERROR),
            5 => Ok(SocketOption::DONTROUTE),
            6 => Ok(SocketOption::BROADCAST),
            7 => Ok(SocketOption::SNDBUF),
            8 => Ok(SocketOption::RCVBUF),
            9 => Ok(SocketOption::KEEPALIVE),
            10 => Ok(SocketOption::OOBINLINE),
            11 => Ok(SocketOption::NoCheck),
            12 => Ok(SocketOption::PRIORITY),
            13 => Ok(SocketOption::LINGER),
            14 => Ok(SocketOption::BSDCOMPAT),
            15 => Ok(SocketOption::REUSEPORT),
            16 => Ok(SocketOption::PASSCRED),
            17 => Ok(SocketOption::PEERCRED),
            18 => Ok(SocketOption::RCVLOWAT),
            19 => Ok(SocketOption::SNDLOWAT),  
            20 => Ok(Self::RcvtimeoOld),
            21 => Ok(Self::SndtimeoOld),
            22 => Ok(Self::SecurityAuthentication),
            23 => Ok(Self::SecurityEncryptionTransport),
            24 => Ok(Self::SecurityEncryptionNetwork),
            25 => Ok(Self::BINDTODEVICE),
            26 => Ok(Self::AttachFilter),
            27 => Ok(Self::DetachFilter),
            32 => Ok(Self::SNDBUFFORCE),
            33 => Ok(Self::RCVBUFFORCE), 
            50 => Ok(Self::SO_ATTACH_BPF),
            opt => {
                log::debug!("[SocketOpt] unsupported option: {opt}");
                Err(Self::Error::EINVAL)
            }
        }
    }
}

#[derive(Debug,PartialEq,Eq,Clone,Copy)]
#[allow(missing_docs)]
pub enum TcpSocketOption {
    NODELAY = 1, // disable nagle algorithm and flush
    MAXSEG = 2,
    INFO = 11,
    CONGESTION = 13,
}

impl SocketOption {
    pub fn set(&self, socket: &crate::net::socket::Socket, opt: &[u8]) -> SockResult<isize> {
        match self {
            SocketOption::REUSEADDR | SocketOption:: DONTROUTE => {
                if opt.len() < 4 {
                    return Err(SysError::EINVAL)
                }
                let addr = i32::from_ne_bytes(<[u8; 4]>::try_from(&opt[0..4]).unwrap());
                // set reuse addr option
                socket.sk.set_reuse_addr(addr != 0);
                Ok(0)
            }

            SocketOption::REUSEPORT => {
                let value = opt.get(..4).ok_or(SysError::EINVAL)?;
                let value = i32::from_ne_bytes(value.try_into().unwrap());
                socket.sk.set_reuse_port(value != 0);
                Ok(0)
            }

            SocketOption::SNDBUF => {
                if opt.len() < 4 {
                    return Err(SysError::EINVAL);
                }
                let len = i32::from_ne_bytes(<[u8; 4]>::try_from(&opt[0..4]).unwrap());
                socket.set_send_buf_size(len as usize);
                Ok(0)
            }

            SocketOption::RCVBUF => {
                if opt.len() < 4 {
                    return Err(SysError::EINVAL);
                }
                let len = i32::from_ne_bytes(<[u8; 4]>::try_from(&opt[0..4]).unwrap());
                socket.set_recv_buf_size(len as usize);
                Ok(0)
            }

            SocketOption::KEEPALIVE => {
                if opt.len() < 4 {
                    return Err(SysError::EINVAL);
                }
                let len_opt = u32::from_ne_bytes(<[u8; 4]>::try_from(&opt[0..4]).unwrap());
                let expire = if len_opt != 0 {
                    Some(Duration::from_secs(60 as u64))
                }else {
                    None
                };
                match &socket.sk {
                    Sock::TCP(tcp) => {
                        if let Some(handle) = tcp.handle(){
                            SOCKET_SET.with_socket_mut::<smoltcp::socket::tcp::Socket,_,_>(handle, |socket| {
                                socket.set_keep_alive(expire);
                            });
                        }
                    }
                    _ =>{}
                }
                socket.set_recv_buf_size(len_opt as usize);
                Ok(0)
            }

            SocketOption::RcvtimeoOld => {
                if opt.len() < size_of::<TimeVal>() {
                    return Err(SysError::EINVAL);
                }
                let word = size_of::<usize>();
                let sec = isize::from_ne_bytes(opt[..word].try_into().unwrap());
                let usec = isize::from_ne_bytes(opt[word..2 * word].try_into().unwrap());
                if !(0..1_000_000).contains(&usec) {
                    return Err(SysError::EDOM);
                }
                if let Sock::TCP(tcp) = &socket.sk {
                    let timeout = TimeVal { sec: sec.max(0) as usize, usec: usec as usize };
                    let timeout = if sec < 0 {
                        Some(TimeVal::ZERO)
                    } else if timeout.is_zero() {
                        None
                    } else {
                        Some(timeout)
                    };
                    tcp.set_timeout(timeout);
                }
                Ok(0)
            }

            SocketOption::SNDBUFFORCE => {
                if opt.len() < 4 {
                    return Err(SysError::EINVAL);
                }
                let raw = u32::from_ne_bytes(opt[0..4].try_into().unwrap());
                let val_i32 = if raw > i32::MAX as u32 {
                    i32::MAX
                } else {
                    raw as i32
                };
                socket.set_send_buf_size(val_i32 as usize);
                Ok(0)
            },

            _ => {
                Ok(0)
            }
        }
    }

    /// get socket option value
    pub fn get(&self, socket: &crate::net::socket::Socket, opt: usize,  opt_len: UserPtrRaw<u32>, task: &Arc<TaskControlBlock> ) -> SockResult<isize>{
        let opt_len_r= opt_len.ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        let opt_len_w = opt_len.ensure_write(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?;
        let buf_len = *opt_len_r.to_ref()  as usize;
        match self {
            SocketOption::REUSEADDR | SocketOption::REUSEPORT => {
                if buf_len < size_of::<i32>() {
                    return Err(SysError::EINVAL);
                }
                let enabled = if *self == SocketOption::REUSEADDR {
                    socket.sk.get_reuse_addr_flag()
                } else {
                    socket.sk.get_reuse_port()
                };
                let value = i32::from(enabled);
                let opt_w = UserSliceRaw::new(opt as *mut u8, 4)
                    .ensure_write(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?;
                opt_w.to_mut().copy_from_slice(&value.to_ne_bytes());
                opt_len_w.write(4);
                Ok(0)
            }

            SocketOption::DONTROUTE => {
                if buf_len < 4 {
                    return Err(SysError::EINVAL)
                }
                let value: i32 = if socket.dont_route {1}else {0};
                let opt_w = UserSliceRaw::new(opt as *mut u8, 4)
                    .ensure_write(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?;
                opt_w.to_mut().copy_from_slice(&value.to_ne_bytes());
                opt_len_w.write(4);
                Ok(0)
            }

            SocketOption::SNDBUF => {
                let size = socket.get_send_buf_size() as i32;
                let opt_w = UserSliceRaw::new(opt as *mut u8, 4)
                    .ensure_write(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?;
                opt_w.to_mut().copy_from_slice(&size.to_ne_bytes());
                opt_len_w.write(4);
                Ok(0)
            }

            SocketOption::RCVBUF => {
                let size = socket.get_recv_buf_size() as i32;
                let opt_w = UserSliceRaw::new(opt as *mut u8, 4)
                    .ensure_write(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?;
                opt_w.to_mut().copy_from_slice(&size.to_ne_bytes());
                opt_len_w.write(4);
                Ok(0)
            }

            SocketOption::KEEPALIVE => {
                if buf_len < 4 {
                    return Err(SysError::EINVAL)
                }
                let opt_w = UserSliceRaw::new(opt as *mut u8, 4)
                                    .ensure_write(&mut task.get_vm_space().lock())
                                    .ok_or(SysError::EFAULT)?;
                match &socket.sk {
                    Sock::TCP(tcp) => {
                        if let Some(handle) = tcp.handle(){
                            SOCKET_SET.with_socket::<smoltcp::socket::tcp::Socket,_,_>(handle, |socket| {
                                let value: i32 = if socket.keep_alive().is_none() {1} else {0};
                                opt_w.to_mut().copy_from_slice(&value.to_ne_bytes());
                                opt_len_w.write(4);
                            });
                        }
                    }
                    _ => {}
                }
                Ok(0)
            }

            SocketOption::RcvtimeoOld => {
                if let Sock::TCP(tcp) = &socket.sk {
                    let timeout = tcp.get_timeout().unwrap_or(TimeVal::ZERO);
                    let size = buf_len.min(size_of::<TimeVal>());
                    if size > 0 {
                        let output = UserSliceRaw::new(opt as *mut u8, size)
                            .ensure_write(&mut task.get_vm_space().lock())
                            .ok_or(SysError::EFAULT)?;
                        output.to_mut().copy_from_slice(&TimeVal::_as_bytes(&timeout)[..size]);
                    }
                    opt_len_w.write(size as u32);
                }
                Ok(0)
            }

            _ => {
                Ok(0)
            }
        }
    }
}
impl TryFrom<usize> for TcpSocketOption {
    type Error = SysError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(TcpSocketOption::NODELAY),
            2 => Ok(TcpSocketOption::MAXSEG),
            11 => Ok(TcpSocketOption::INFO),
            13 => Ok(TcpSocketOption::CONGESTION),
            opt => {
                log::debug!("[TcpSocketOpt] unsupported option: {opt}");
                Err(Self::Error::EINVAL)
            }
        }
    }
}

impl TcpSocketOption {
    pub fn set(&self, raw_socket: &crate::net::socket::Socket, opt: &[u8]) -> SockResult<isize> {
        match &raw_socket.sk {
            Sock::TCP(tcp) => {
                if let Some(handle) = tcp.handle(){
                    let res: Result<isize, SysError> = SOCKET_SET.with_socket_mut::<smoltcp::socket::tcp::Socket,_,_>(handle, |socket| {
                        match self {
                            TcpSocketOption::NODELAY => {
                                if opt.len() < 4 {
                                    return Err(SysError::EINVAL);
                                }
                                let opt_value = u32::from_be_bytes(<[u8; 4]>::try_from(&opt[0..4]).unwrap());
                                socket.set_nagle_enabled(opt_value == 0);
                                return Ok(0);
                            }
                            TcpSocketOption::MAXSEG => return Ok(0),
                            TcpSocketOption::INFO => {return Ok(0);},
                            TcpSocketOption::CONGESTION => {
                                let name = String::from_utf8(Vec::from(opt)).map_err(|_| SysError::EINVAL)?;
                                raw_socket.set_congestion(name);
                                return Ok(0);
                            },
                        }
                    });
                    return res;
                }else {
                    Ok(0)
                }
                
            }
            _ => {Ok(0)},
        }
    }

    pub fn get(&self, rawsocket: &crate::net::socket::Socket, opt_addr: usize, opt_len:UserPtrRaw<u32>, task: &Arc<TaskControlBlock>) -> SockResult<isize> {
        let opt_len_r = opt_len.ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        let buf_len = *opt_len_r.to_ref();
        let opt_len_w = opt_len.ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        match &rawsocket.sk {
            Sock::TCP(tcp) => {
                if let Some(handle) = tcp.handle(){
                    let res: Result<isize, SysError> = SOCKET_SET.with_socket_mut::<smoltcp::socket::tcp::Socket,_,_>(handle, |socket| {
                        match self {
                            TcpSocketOption::NODELAY => {
                                if buf_len < 4 {
                                    return Err(SysError::EINVAL);
                                }
                                let value: i32 = if socket.nagle_enabled() {0} else {1};
                                let value = value.to_ne_bytes();
                                let opt_addr_w = UserSliceRaw::new(opt_addr as *mut u8, 4)
                                    .ensure_write(&mut task.get_vm_space().lock())
                                    .ok_or(SysError::EFAULT)?;
                                opt_addr_w.to_mut().copy_from_slice(&value);
                                opt_len_w.write(4);
                                Ok(0)
                            }
                            TcpSocketOption::MAXSEG => {
                                let segment = i32::from(crate::net::tcp_ipv4_segment_size(handle)).to_ne_bytes();
                                let len = (buf_len as usize).min(segment.len());
                                if len > 0 {
                                    let out = UserSliceRaw::new(opt_addr as *mut u8, len)
                                        .ensure_write(&mut task.get_vm_space().lock())
                                        .ok_or(SysError::EFAULT)?;
                                    out.to_mut().copy_from_slice(&segment[..len]);
                                }
                                opt_len_w.write(len as u32);
                                Ok(0)
                            }
                            TcpSocketOption::INFO => {Ok(0)},
                            TcpSocketOption::CONGESTION => {
                                let bytes = rawsocket.get_congestion();
                                let bytes = bytes.as_bytes();
                                let len = bytes.len();
                                let opt_addr_w = UserSliceRaw::new(opt_addr as *mut u8, len)
                                    .ensure_write(&mut task.get_vm_space().lock())
                                    .ok_or(SysError::EFAULT)?;
                                opt_addr_w.to_mut().copy_from_slice(bytes);
                                opt_len_w.write(len as u32);
                                Ok(0)
                            },
                        }
                    });
                    res
                } else if tcp.is_loopback() {
                    match self {
                        TcpSocketOption::NODELAY => {
                            if buf_len < 4 {
                                return Err(SysError::EINVAL);
                            }
                            let value = 1i32.to_ne_bytes();
                            let opt_addr_w = UserSliceRaw::new(opt_addr as *mut u8, 4)
                                .ensure_write(&mut task.get_vm_space().lock())
                                .ok_or(SysError::EFAULT)?;
                            opt_addr_w.to_mut().copy_from_slice(&value);
                            opt_len_w.write(4);
                            Ok(0)
                        }
                        TcpSocketOption::MAXSEG => {
                            let segment = (65535i32 - 40).to_ne_bytes();
                            let len = (buf_len as usize).min(segment.len());
                            if len > 0 {
                                let out = UserSliceRaw::new(opt_addr as *mut u8, len)
                                    .ensure_write(&mut task.get_vm_space().lock())
                                    .ok_or(SysError::EFAULT)?;
                                out.to_mut().copy_from_slice(&segment[..len]);
                            }
                            opt_len_w.write(len as u32);
                            Ok(0)
                        }
                        TcpSocketOption::INFO => Ok(0),
                        TcpSocketOption::CONGESTION => {
                            let bytes = rawsocket.get_congestion();
                            let bytes = bytes.as_bytes();
                            let len = bytes.len();
                            let opt_addr_w = UserSliceRaw::new(opt_addr as *mut u8, len)
                                .ensure_write(&mut task.get_vm_space().lock())
                                .ok_or(SysError::EFAULT)?;
                            opt_addr_w.to_mut().copy_from_slice(bytes);
                            opt_len_w.write(len as u32);
                            Ok(0)
                        }
                    }
                } else {
                    Ok(0)
                }
            }
            _ => Ok(0)
        }
    }
}

#[repr(usize)]
#[allow(non_camel_case_types)]
pub enum Ipv6Option {
    UNICAST_HOPS = 4,
    MULTICAST_IF = 9,
    MULTICAST_HOPS = 10,
    //fake
    IPV6_DEV = 26,
    IPV6_ONLY = 27,
    PACKET_INFO = 61,
    RECV_TRAFFIC_CLASS = 66,
    TRAFFIC_CLASS = 67,
}
impl TryFrom<usize> for Ipv6Option {
    type Error = SysError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        match value {
            4 => Ok(Ipv6Option::UNICAST_HOPS),
            9 => Ok(Ipv6Option::MULTICAST_IF),
            10 => Ok(Ipv6Option::MULTICAST_HOPS),
            26 => Ok(Ipv6Option::IPV6_DEV),
            27 => Ok(Ipv6Option::IPV6_ONLY),
            61 => Ok(Ipv6Option::PACKET_INFO),
            66 => Ok(Ipv6Option::RECV_TRAFFIC_CLASS),
            67 => Ok(Ipv6Option::TRAFFIC_CLASS),
            _ => {
                log::debug!("[Ipv6Option] unsupported option: {value}");
                Err(Self::Error::EINVAL)
            }
        }
    }
}

impl Ipv6Option {
    pub fn set(&self, socket: &crate::net::socket::Socket, opt: &[u8]) -> SockResult<isize> {
        Ok(0)
    }
}

pub enum AlgOption {
    AlgSetKey = 1,
    AlgSetIV = 2,
    AlgSetAeadAuthsize = 3,
    AlgSetOP = 4,
}

impl TryFrom<usize> for AlgOption {
    type Error = SysError;
    fn try_from(value: usize) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(AlgOption::AlgSetKey),
            2 => Ok(AlgOption::AlgSetIV),
            3 => Ok(AlgOption::AlgSetAeadAuthsize),
            4 => Ok(AlgOption::AlgSetOP),
            _ => {
                log::debug!("[AlgOption] unsupported option: {value}");
                Err(Self::Error::EINVAL)
            }
        }
    }
}

impl AlgOption {
    pub fn set(&self, socket: &crate::net::socket::Socket, opt: &[u8]) -> SockResult<isize> {
        match self {
            AlgOption::AlgSetKey => {
                // socket.alg_instance.lock().set_alg_key(opt);
                log::debug!("[AlgOption] key is set: {:x?}", opt);
                match socket.set_raw_key(opt) {
                    Ok(_) => Ok(0),
                    Err(e) => Err(e)
                }
                
            }
            _ => Err(SysError::ENOPROTOOPT),
        }
    }
}

///SolPacketOption
pub enum SolPacketOption {
    V3 = 2,
    FanOutRollOver = 3,
    RxRing = 5,
    Version = 10,
    Reserve = 12,
    VnetHdr = 15,
    FanOut = 18,
}

impl TryFrom<usize> for SolPacketOption {
    type Error = SysError;
    fn try_from(value: usize) -> Result<Self, Self::Error> {
        match value {
            2 => Ok(SolPacketOption::V3),
            3 => Ok(SolPacketOption::FanOutRollOver),
            5 => Ok(SolPacketOption::RxRing),
            10 => Ok(SolPacketOption::Version),
            12 => Ok(SolPacketOption::Reserve),
            15 => Ok(SolPacketOption::VnetHdr),
            18 => Ok(SolPacketOption::FanOut),
            _ => {  
                log::debug!("[SolPacketOption] unsupported option: {value}");
                Err(Self::Error::EINVAL)
            }
        }
    }
}

/// tpacket version
const TPACKET_V1: i32 = 0;
const TPACKET_V2: i32 = 1;
const TPACKET_V3: i32 = 2;

#[repr(C)]
#[derive(Copy, Clone)]
struct TpacketReq3 {
    tp_block_size:      u32,
    tp_block_nr:        u32,
    tp_frame_size:      u32,
    tp_frame_nr:        u32,
    tp_retire_blk_tov:  u32,
    tp_sizeof_priv:     u32,
    tp_feature_req_word:u32,
}

impl SolPacketOption {
    pub fn set(&self, socket: &crate::net::socket::Socket, opt: &[u8]) -> SockResult<isize> {
        match self {
            SolPacketOption::RxRing => {
                let expect = size_of::<TpacketReq3>();
                if opt.len() < expect {
                    return Err(SysError::EINVAL);
                }
                log::debug!("set rx ring: {:x?}", opt);
                let req: &TpacketReq3 = unsafe {
                    &*(opt.as_ptr() as *const TpacketReq3)
                };
                if req.tp_sizeof_priv >= req.tp_block_size {
                    return Err(SysError::EINVAL);
                }
                Ok(0)
            },
            SolPacketOption::Version => {
                if opt.len() < 4 {
                    return Err(SysError::EINVAL);
                }
                let version = i32::from_ne_bytes(opt[0..4].try_into().unwrap());
                if version < TPACKET_V1 || version > TPACKET_V3 {
                    return Err(SysError::EINVAL);
                }
                socket.set_packet_version(version as u32);
                Ok(0)
            }
            _ => {
                Ok(0)
            }
        }
    }
}
// ============================== 
/// socket configure interface for user
/// level: protocel level at which the option resides,
/// option name
pub fn sys_setsockopt  (
    fd: usize,
    level: usize,
    option_name: usize,
    option_value: usize,
    option_len: usize,
) -> SysResult {
    let Ok(level) = SocketLevel::try_from(level) else{
        log::error!("unsupported socket level {} ",level);
        return Err(SysError::ENOPROTOOPT);
    };
    let task = current_task().unwrap();
    let socket_file = task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;

    let opt_val_r = UserSliceRaw::new(option_value as *const u8, option_len)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    
    let mut kernel_opt: Vec<u8> = vec![0; option_len];
    kernel_opt.copy_from_slice(opt_val_r.to_ref());
    
    match level {
        SocketLevel::IpprotoIp => {
            let Ok(option) = IpOption::try_from(option_name) else {
                return Err(SysError::ENOPROTOOPT);
            };
            option.set(&socket_file, kernel_opt.as_slice())
        }
        SocketLevel::SolSocket => {
            let Ok(option) = SocketOption::try_from(option_name) else {
                return Err(SysError::ENOPROTOOPT);
            };
            option.set(&socket_file, kernel_opt.as_slice())
        }
        SocketLevel::IpprotoTcp => {
            let Ok(option) = TcpSocketOption::try_from(option_name) else{
                return Err(SysError::ENOPROTOOPT);
            };
            option.set(&socket_file, kernel_opt.as_slice())
        }
        SocketLevel::IpprotoIpv6 => {
            let Ok(option) = Ipv6Option::try_from(option_name) else {
                return Err(SysError::ENOPROTOOPT);
            };
            option.set(&socket_file, &kernel_opt.as_slice())
        }
        SocketLevel::SolAlg => {
            let Ok(alg_op) = AlgOption::try_from(option_name) else {
                log::error!("unsupported alg option: {option_name}");
                return Err(SysError::ENOPROTOOPT);
            };
            let opt_val_alg_r = UserSliceRaw::new(option_value as *const u8, 32)
                .ensure_read(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
    
            let mut kernel_opt: Vec<u8> = vec![0; 32];
            kernel_opt.copy_from_slice(opt_val_alg_r.to_ref());
            alg_op.set(&socket_file, &kernel_opt.as_slice())
        }
        SocketLevel::SolPacket => {
            let Ok(sol_packet_op) = SolPacketOption::try_from(option_name) else {
                return Err(SysError::ENOPROTOOPT);
            };
            sol_packet_op.set(&socket_file, &kernel_opt.as_slice())
        }
    }

}
/// get socket configure interface for user
pub fn sys_getsockopt (
    fd: usize,
    level: usize,
    option_name: usize,
    option_value: usize,
    option_len: usize,
) -> SysResult {
    if option_len == 0 {
        return Err(SysError::EFAULT);
    }
    let opt_len_r = UserPtrRaw::new(option_len as *mut u32)
        .ensure_read(&mut current_task().unwrap().get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let buf_len = *opt_len_r.to_ref() as u32;
    if buf_len > 1000 {
        return Err(SysError::EINVAL);
    }
    if option_value == 0 {
        return Err(SysError::EFAULT);
    }
    let Ok(level) = SocketLevel::try_from(level) else {
        return Err(SysError::EOPNOTSUPP);
    };
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| {
        table.get_file(fd)})?;
    let socket_file = match file.downcast_ref::<socket::Socket>() {
       Some(s) => s,
        None => return Err(SysError::ENOTSOCK),
    };
    match level {
        SocketLevel::IpprotoIp => {
            // todo not set currently
            let _option = SocketOption::try_from(option_name).map_err(|_err| SysError::ENOPROTOOPT)?;
            return Ok(0);
        }
        SocketLevel::SolSocket => {
            let option = SocketOption::try_from(option_name).map_err(|_err| SysError::ENOPROTOOPT)?;
            let res = option.get(socket_file, option_value, UserPtrRaw::new(option_len as *mut u32), task);
            return res;
        }
        SocketLevel::IpprotoTcp => {
            let option = TcpSocketOption::try_from(option_name).map_err(|_err| SysError::ENOPROTOOPT)?;
            let res = option.get(socket_file, option_value, UserPtrRaw::new(option_len as *mut u32), task);
            return res;
        }
        SocketLevel::IpprotoIpv6 => {
            return Ok(0);
        }
        _ => {
            return Err(SysError::ENOPROTOOPT);
        }
    }
}

/// sys_shutdown() allows a greater control over the behaviour of connection-oriented sockets.
/// todo : how used for indicate read is shut down, write is shut down, or both 
pub fn sys_shutdown(fd: usize, how: usize) -> SysResult {
    if how > crate::net::SHUTRDWR as usize { return Err(SysError::EINVAL); }
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    let task = current_task().unwrap();
    let socket_file = task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    socket_file.sk.shutdown(how as u8)?;
    log::debug!("shutdown: fd: {}, how: {}", fd, how);
    Ok(0)
}
/// create a pair of connected sockets
pub fn sys_socketpair(domain: usize, types: usize, protocol: usize, sv: usize) -> SysResult {
    let proto=match Protocol::try_from(protocol) {
        Ok(res) => res,
        Err(_align) => {
            return Err(SysError::EINVAL);
        }
    };

    let domain = match SaFamily::try_from(domain as u16) {
        Ok(d) => d,
        Err(_) => {
            return Err(SysError::EAFNOSUPPORT);
        },
    };

    let sock_type = match SocketType::try_from(types as i32) {
        Ok(socktype) => socktype,
        Err(e) => return Err(e), 
    };

    let task = current_task().unwrap();

    let sv = UserPtrRaw::new(sv as *mut [u32; 2])
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;

    if domain == SaFamily::AfInet {
        match sock_type {
            SocketType::RAW => {
                return Err(SysError::EPROTONOSUPPORT);
            },
            SocketType::DGRAM => {
                if proto == Protocol::UDP {
                    return Err(SysError::EOPNOTSUPP);
                }else {
                    return Err(SysError::EPROTONOSUPPORT);
                }
            },
            SocketType::STREAM => {
                if proto == Protocol::TCP {
                    return Err(SysError::EOPNOTSUPP);
                }else {
                    return Err(SysError::EPROTONOSUPPORT);
                }
            },
            _ => {
                return Err(SysError::EPROTONOSUPPORT);
            }   
        }
    }

    else if domain != SaFamily::AfUnix {
        return Err(SysError::EAFNOSUPPORT);
    }

    let mut flags = OpenFlags::empty();
    let mut nonblock = false;
    if types & (SOCK_NONBLOCK as usize) != 0 {
        flags |= OpenFlags::O_NONBLOCK;
        nonblock = true;
    }
    if types & (SOCK_CLOEXEC as usize) != 0 {
        flags |= OpenFlags::O_CLOEXEC;
    }
    let (raw1, raw2) = make_socketpair(domain, sock_type, 16 * 4096, nonblock, protocol as u8);
    raw1.file_inner().flags.update(|old| old | flags);
    raw2.file_inner().flags.update(|old| old | flags);
    
    task.with_mut_fd_table(|table| -> SockResult <()> {
        // put first file
        let fd1 = table.alloc_fd()?;
        log::debug!("fd1: {}", fd1);
        let fdinfo1 = FdInfo{
            file:raw1,
            flags: FdFlags::from(flags),
        };
        table.put_file(fd1, fdinfo1)?;
        
        // put second file
        let fd2 = table.alloc_fd()?;
        log::debug!("fd2: {}", fd2);
        let fdinfo2 = FdInfo{
            file:raw2,
            flags:FdFlags::from(flags)
        };
        table.put_file(fd2, fdinfo2)?;
        sv.write([fd1 as u32, fd2 as u32]);
        Ok(())
    })?;
    Ok(0)
}

/// msghdr structure for recvmsg() and sendmsg() system calls
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MsgHdr {
    /// ptr points to peer address
    pub msg_name: usize,
    /// addr len
    pub msg_namelen: u32,
    /// iovecs ptr
    pub msg_iov: usize,
    /// iovecs len
    pub msg_iovlen: u32,
    /// ancillary data ptr
    pub msg_control: usize,
    /// ancillary data len
    pub msg_controllen: u32,
    /// flags
    pub msg_flags: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
/// accillary data object information for recvmsg() and sendmsg() system calls
pub struct CmsgHdr {
    /// level
    pub cmsg_level: u32,
    /// type
    pub cmsg_type: u32,
    /// data len
    pub cmsg_len: u32,
}

/// send a message through a connection-mode or connectionless-mode socket. 
pub async fn sys_sendmsg(
    fd: usize,
    msg: usize,
    flags: usize,
)-> SysResult {
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    let task = current_task().unwrap();
    if flags != 0 {
        log::debug!("unsupported flags: {}", flags);
    }
    let socket_file = task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    // let msg_ptr = msg as *const MsgHdr;
    // let msg = unsafe { msg_ptr.read() };
    let msg = *UserPtrRaw::new(msg as *const MsgHdr)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?
        .to_ref();
    // if msg.msg_controllen != 0 {
    //     log::warn!("unsupported control data");
    // }
    let mut peer_addr = None;
    if socket_file.domain != SaFamily::Alg && socket_file.domain != SaFamily::AfUnix {
        if msg.msg_namelen > 0 {
            let addr = sockaddr_reader(msg.msg_name, msg.msg_namelen as usize, task)?;
            peer_addr = Some(addr.into_endpoint()?);
        }
    }

    let iovs_slice = UserSliceRaw::new(msg.msg_iov as *const IoVec, msg.msg_iovlen as usize)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let iovs = iovs_slice.to_ref();

    // todo: use control data in af_alg case
    let control_slice = UserSliceRaw::new(msg.msg_control as *const u8, msg.msg_controllen as usize)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;

    let mut kernel_iovec_buf = Vec::new();
    let total_len: usize = iovs.iter().map(|iov| iov.len as usize ).sum();
    if total_len > 0{
        kernel_iovec_buf.resize(total_len, 0);
        let mut offset = 0;
        for iov in iovs.iter() {
            let len = iov.len as usize;
            if len > 0 {
                let src = UserSliceRaw::new(iov.base as *const u8, iov.len)
                    .ensure_read(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?;
                kernel_iovec_buf[offset..offset+len].copy_from_slice(src.to_ref());
                offset += len;
            }
        }
    }
    if socket_file.domain == SaFamily::Alg {
        // todo: encode the given msg then return encode len in recv
        return encode(&socket_file, iovs, control_slice.to_ref())
    }

    let dontwait = flags & MsgFlags::MSG_DONTWAIT.bits() as usize != 0;
    let udp = matches!(&socket_file.sk, Sock::UDP(_));
    if udp { task.set_interruptable(); }
    let result = socket_file.sk.send_flags(kernel_iovec_buf.as_slice(), peer_addr, dontwait).await;
    if udp { current_task().unwrap().set_running(); }
    result.map(|n| n as isize)
}

bitflags::bitflags! {
    /// `recv`/`send` flags (from `<sys/socket.h>`).
    pub struct MsgFlags: u32 {
        const MSG_OOB         = 0x01;        // Process out-of-band data.
        const MSG_PEEK        = 0x02;        // Peek at incoming messages.
        const MSG_DONTROUTE   = 0x04;        // Don’t use local routing.
        const MSG_CTRUNC      = 0x08;        // Control data lost before delivery.
        const MSG_PROXY       = 0x10;        // Supply or ask second address.
        const MSG_TRUNC       = 0x20;
        const MSG_DONTWAIT    = 0x40;        // Nonblocking IO.
        const MSG_EOR         = 0x80;        // End of record.
        const MSG_WAITALL     = 0x100;       // Wait for a full request.
        const MSG_FIN         = 0x200;
        const MSG_SYN         = 0x400;
        const MSG_CONFIRM     = 0x800;       // Confirm path validity.
        const MSG_RST         = 0x1000;
        const MSG_ERRQUEUE    = 0x2000;      // Fetch message from error queue.
        const MSG_NOSIGNAL    = 0x4000;      // Do not generate SIGPIPE.
        const MSG_MORE        = 0x8000;      // Sender will send more.
        const MSG_WAITFORONE  = 0x10000;     // Wait for at least one packet.
        const MSG_BATCH       = 0x40000;     // sendmmsg: more messages coming.
        const MSG_ZEROCOPY    = 0x4000000;   // Use user data in kernel path.
        const MSG_FASTOPEN    = 0x20000000;  // Send data in TCP SYN.
        const MSG_CMSG_CLOEXEC= 0x40000000;  // Set CLOEXEC on SCM_RIGHTS fds.
    }
}

/// receive a message from a connection-mode or connectionless-mode socket.
pub async fn sys_recvmsg(
    fd: usize,
    msg: usize,
    flags: usize,
) -> SysResult {
    log::debug!("[sys_recvmsg] into sys_recvmsg");
    if (fd as isize) < 0 {
        return Err(SysError::EBADF);
    }
    if flags != 0 {
        log::debug!("unsupported flags: {}", flags);
    }
    let flags = MsgFlags::from_bits(flags as u32).ok_or(SysError::EINVAL)?;
    if flags.contains(MsgFlags::MSG_OOB) {
        return Err(SysError::EINVAL);
    }
    if flags.contains(MsgFlags::MSG_ERRQUEUE) {
        return Err(SysError::EAGAIN);
    }

    let task = current_task().unwrap();
    let socket_file = task.with_fd_table(|table| {
        table.get_file(fd)})?
        .downcast_arc::<socket::Socket>()
        .map_err(|_| SysError::ENOTSOCK)?;
    // Snapshot descriptors before sleeping. A sibling can edit/unmap the
    // iovec array while we wait, including by aliasing a receive buffer.
    let (inner_msg, iovs) = {
        let mut vm = task.get_vm_space().lock();
        if msg == 0 || msg % mem::align_of::<MsgHdr>() != 0 {
            return Err(SysError::EFAULT);
        }
        let header = *UserPtrRaw::new(msg as *const MsgHdr)
            .ensure_read(&mut vm).ok_or(SysError::EFAULT)?.to_ref();
        if (header.msg_namelen as i32) < 0 || (header.msg_controllen as i32) < 0 {
            return Err(SysError::EINVAL);
        }
        let count = header.msg_iovlen as usize;
        if count > super::fs::IOV_MAX { return Err(SysError::EMSGSIZE); }
        if count == 0 { return Ok(0); }
        if header.msg_iov == 0 || header.msg_iov % mem::align_of::<IoVec>() != 0 {
            return Err(SysError::EFAULT);
        }
        let vectors = UserSliceRaw::new(header.msg_iov as *const IoVec, count)
            .ensure_read(&mut vm).ok_or(SysError::EFAULT)?.to_ref().to_vec();
        (header, vectors)
    };
    // Same maximum per receive as recvfrom. No allocation proportional
    // to an unchecked userspace length. A UDP packet always fits.
    let cap = iovs.iter().fold(0usize, |n, v| n.saturating_add(v.len)).min(256 * 1024);
    if cap == 0 { return Ok(0); }
    let mut tmp_buf = vec![0u8; cap];
    task.set_interruptable();
    let result = socket_file.sk.recv_flags(&mut tmp_buf,
        flags.contains(MsgFlags::MSG_DONTWAIT)).await;
    let task = current_task().unwrap();
    task.set_running();
    let (recv_len, src_addr) = result?;
    if recv_len == 0 { return Ok(0); }

    let mut copied = 0;
    let mut vm = task.get_vm_space().lock();
    for iov in &iovs {
        if copied == recv_len { break; }
        let n = iov.len.min(recv_len - copied);
        if n == 0 { continue; }
        let dst = UserSliceRaw::new(iov.base as *mut u8, n)
            .ensure_write(&mut vm).ok_or(SysError::EFAULT)?;
        crate::utils::fast_copy(dst.to_mut(), &tmp_buf[copied..copied + n]);
        copied += n;
    }

    if inner_msg.msg_name != 0 {
        let length = copy_socket_address(&mut vm, inner_msg.msg_name,
            inner_msg.msg_namelen, &SockAddr::from_endpoint(src_addr))?;
        let length_addr = msg + core::mem::offset_of!(MsgHdr, msg_namelen);
        UserPtrRaw::new(length_addr as *const u32)
            .ensure_write(&mut vm).ok_or(SysError::EFAULT)?
            .write(length);
    }
    Ok(copied as isize)
}

pub fn sockaddr_reader(addr: usize, addr_len: usize, task: &Arc<TaskControlBlock>) -> Result<SockAddr, SysError> {
    let addr = *(UserPtrRaw::new(addr as *const SockAddr)
    .ensure_read(&mut task.get_vm_space().lock())
    .ok_or(SysError::EFAULT)?)
    .to_ref();
    let family = unsafe {
        SaFamily::try_from(addr.family)?
    };
    log::debug!("[sockaddr_reader] family: {:?}, addr_len: {}", family, addr_len);
    match family {
        SaFamily::AfInet => {
            if addr_len < size_of::<SockAddrIn4>() {
                return Err(SysError::EINVAL);
            }
            return Ok(addr);
        }
        SaFamily::AfInet6 => {
            if addr_len < size_of::<SockAddrIn6>() {
                return Err(SysError::EINVAL);
            }
            Ok(addr)
        },
        SaFamily::AfUnix => {
            if addr_len < size_of::<SockAddrUn>() {
                log::debug!("in this, size of SockAddrUn: {}",size_of::<SockAddrUn>());
                return Err(SysError::EINVAL);
            }
           Ok(addr)
        },
        SaFamily::Alg => {
            if addr_len < size_of::<SockAddrAlg>() {
                return Err(SysError::EINVAL);
            }
            Ok(addr)
        }
        _ => {
            return Err(SysError::EINVAL);
        }
    }
}

pub fn sockaddr_writer(task: &Arc<TaskControlBlock>, addr: usize, len: usize, address: SockAddr) -> SockResult<()> {
    if addr == 0 {
        return Ok(());
    }
    // Keep the socklen read/write and address preflight in one VM critical
    // section. Both permissions are checked before publishing the address.
    let mut vm = task.get_vm_space().lock();
    let length = UserPtrRaw::new(len as *const u32);
    let capacity = *length.ensure_read(&mut vm).ok_or(SysError::EFAULT)?.to_ref();
    let length = length.ensure_write(&mut vm).ok_or(SysError::EFAULT)?;
    length.write(copy_socket_address(&mut vm, addr, capacity, &address)?);
    Ok(())
}

fn copy_socket_address(vm: &mut crate::mm::UserVmSpace, addr: usize, capacity: u32, address: &SockAddr) -> SockResult<u32> {
    let actual = match SaFamily::try_from(unsafe { address.family })? {
        SaFamily::AfInet => size_of::<SockAddrIn4>(),
        SaFamily::AfInet6 => size_of::<SockAddrIn6>(),
        SaFamily::AfUnix => size_of::<SockAddrUn>(),
        _ => return Err(SysError::EAFNOSUPPORT),
    };
    let count = actual.min(capacity as usize);
    if count != 0 {
        // The active address variant initializes these bytes of the union.
        let bytes = unsafe { core::slice::from_raw_parts((address as *const SockAddr).cast::<u8>(), count) };
        let output = UserSliceRaw::new(addr as *const u8, count)
            .ensure_write(vm).ok_or(SysError::EFAULT)?;
        output.to_mut().copy_from_slice(bytes);
    }
    Ok(actual as u32)
}

///set host name
pub async fn sys_sethostname(hostname_ptr: usize, len: usize) -> SysResult {
    if (len as isize) < 0 || (len as isize) > 64 {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    if hostname_ptr == 0 {
        return Err(SysError::EFAULT);
    }
    if hostname_ptr == 0 && len != 0 {
        return Err(SysError::EFAULT);
    }
    let hostname_buf = UserSliceRaw::new(hostname_ptr as *const u8, len)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let hostname = String::from_utf8(hostname_buf.to_ref().to_vec()).map_err(|_| SysError::EINVAL)?;
    log::debug!("[sys_hostname] hostname will be set {}", hostname);
    UTS.lock().set_nodename(&hostname);
    Ok(0)
}

pub async fn sys_gethostname(hostname_ptr: usize, len: usize) -> SysResult {
    if (len as isize) < 0 || (len as isize) > 64 {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    if hostname_ptr == 0 {
        return Err(SysError::EFAULT);
    }
    if hostname_ptr == 0 && len != 0 {
        return Err(SysError::EFAULT);
    }
    let hostname_buf = UserSliceRaw::new(hostname_ptr as *mut u8, len)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let hostname = UTS.lock().get_utsname().nodename;
    hostname_buf.to_mut().copy_from_slice(&hostname[..len]);
    Ok(0)
}

pub fn protocol_check(protocol: u8, sk_type: SocketType) -> SysResult {
    if protocol != 0 {
        let protocol = IpProtocol::try_from(protocol).map_err(|_|SysError::EINVAL)?;
        match protocol {
            IpProtocol::Icmp => {
                if sk_type != SocketType::RAW {
                    return Err(SysError::EPROTONOSUPPORT);
                }
            },
            IpProtocol::Tcp => {
                if sk_type != SocketType::STREAM {
                    return Err(SysError::EPROTONOSUPPORT);
                }
            },
            IpProtocol::Udp => {
                if sk_type != SocketType::DGRAM {
                    return Err(SysError::EPROTONOSUPPORT);
                }
            },
            _ => return Ok(0),
        }
    }
    Ok(0)
}