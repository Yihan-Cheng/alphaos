// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: virtio-drivers 0.9.0 (see Cargo.lock and THIRD_PARTY.md).
//! File and filesystem-related syscalls
use core::{any::Any, cmp, future::{poll_fn, Future}, ops::DerefMut, ptr::copy_nonoverlapping, task::Poll};

use alloc::{collections::VecDeque, string::{String, ToString}, sync::Arc, vec, vec::Vec};
use hal::{addr::{PhysAddrHal, PhysPageNumHal, VirtAddr, VirtAddrHal}, constant::{Constant, ConstantsHal}, instruction::{Instruction, InstructionHal}, pagetable::PageTableHal, println};
use log::{info, warn};
use strum::FromRepr;
use virtio_drivers::PAGE_SIZE;
use crate::{config::BLOCK_SIZE, drivers::BLOCK_DEVICE, fs::{
    fs::CNXFS, get_filesystem, pipefs::make_pipe, vfs::{dentry::{self, global_find_dentry, global_update_dentry}, file::{open_file, SeekFrom}, fstype::MountFlags, inode::{DirentFileType, InodeMode}, Dentry, DentryState, File}, AtFlags, Kstat, OpenFlags, RenameFlags, RwfFlags, SpliceFlags, StatFs, Xstat, XstatMask, BLKSSZGET
}, mm::{translate_uva_checked, vm::{PageFaultAccessType, UserVmSpaceHal}, UserPtrRaw, UserSliceRaw}, processor::context::SumGuard, task::{fs::{FdFlags, FdInfo}, task::TaskControlBlock}, timer::{ffi::TimeSpec, get_current_time_duration}, utils::{block_on, is_page_aligned}};
use crate::utils::{
    path::*,
    string::*,
};
use super::{SysResult,SysError};
use crate::fs::{ext4::Ext4Inode, fanotify, tmpfs::inode::TmpInode, vfs::Inode};
use crate::processor::processor::{current_processor,current_task,current_user_token};

// Keep the datagram future on the task, just like pipe and local TCP
// I/O. Other socket types retain their File implementation.
#[inline]
fn udp_file(file: &dyn File) -> Option<&crate::net::udp::UdpSocket> {
    use crate::net::socket::{Sock, Socket};
    let socket = file.downcast_ref::<Socket>()?;
    if socket.domain == crate::net::SaFamily::Alg { return None; }
    match &socket.sk {
        Sock::UDP(udp) => Some(udp),
        _ => None,
    }
}

#[cold]
pub(super) fn stream_interrupted(task: &TaskControlBlock) -> bool {
    let mut manager = task.sig_manager.lock();
    let deliverable = !manager.get_sigmask();
    manager.wake_sigs = deliverable;
    manager.check_pending_flag(deliverable & !manager.ignored_sets())
}

async fn read_with_signals<T>(
    read: impl Future<Output = Result<T, SysError>>,
) -> Result<T, SysError> {
    let mut read = core::pin::pin!(read);
    let mut armed = false;
    let result = poll_fn(|cx| {
        if let Poll::Ready(result) = read.as_mut().poll(cx) {
            return Poll::Ready(result);
        }
        // Publish the sleep state before checking for a pending signal.
        // An IRQ between the earlier check and publication could otherwise
        // see a running task and leave a newly blocked reader asleep.
        let task = current_task().unwrap();
        if !armed {
            task.set_interruptable();
            armed = true;
        }
        if task.signal_work.load(core::sync::atomic::Ordering::Acquire) && stream_interrupted(task) {
            return Poll::Ready(Err(SysError::EINTR));
        }
        Poll::Pending
    }).await;
    if armed {
        current_task().unwrap().set_running();
    }
    result
}

// Resolve the descriptor once. A blocked operation keeps the same file
// and buffer coordinates even if another thread closes and reuses this fd.
#[repr(usize)]
pub(crate) enum StreamIo {
    // The datagram is queued. Never repeat the write after rescheduling.
    Sent(usize),
    // recv() checks only the actual return length after waking up.
    #[cfg(not(feature = "smp"))]
    SocketRead(Arc<dyn File>, usize, usize),
    // Both local and NIC receive wakers were registered before sleeping.
    #[cfg(not(feature = "smp"))]
    Datagram(Arc<crate::net::socket::Socket>, usize, usize, usize, usize),
    // Keep the original socket and address, never a live send buffer.
    #[cfg(not(feature = "smp"))]
    SocketWrite(Arc<dyn File>, usize, usize),
    #[cfg(not(feature = "smp"))]
    PipeRead(Arc<crate::fs::pipefs::PipeFile>, UserSliceRaw<u8>),
    Read(Arc<dyn File>, crate::mm::UserSlice<u8, crate::mm::WriteMark>, bool),
    Write(Arc<dyn File>, crate::mm::UserSlice<u8, crate::mm::ReadMark>, bool),
}

impl StreamIo {
    #[inline]
    fn complete(&self, result: Result<usize, SysError>) -> SysResult {
        let n = result?;
        if n != 0 && fanotify::has_groups() {
            match self {
                Self::Sent(_) => {},
                #[cfg(not(feature = "smp"))]
                Self::Datagram(..) | Self::SocketRead(..) | Self::SocketWrite(..) => {},
                #[cfg(not(feature = "smp"))]
                Self::PipeRead(file, _) => {
                    let file: Arc<dyn File> = file.clone();
                    fanotify::emit(&file, fanotify::ACCESS);
                }
                Self::Read(file, _, _) => fanotify::emit(file, fanotify::ACCESS),
                Self::Write(file, _, _) => fanotify::emit(file, fanotify::MODIFY),
            }
        }
        Ok(n as isize)
    }

    // PollIo retains only a waker on Pending. The same waker can be
    // registered again when the ordinary interruptible wait is armed.
    #[inline]
    fn try_now(&mut self, cx: &mut core::task::Context<'_>) -> Option<SysResult> {
        let (poll, polled_flag) = match self {
            Self::Sent(_) => return None,
            #[cfg(not(feature = "smp"))]
            Self::Datagram(..) | Self::SocketRead(..) | Self::SocketWrite(..) | Self::PipeRead(..) => return None,
            Self::Read(file, user, polled) => (file.poll_io()?.poll_read(cx, user.to_mut()), polled),
            Self::Write(file, user, polled) => (file.poll_io()?.poll_write(cx, user.to_ref()), polled),
        };
        match poll {
            Poll::Ready(result) => Some(self.complete(result)),
            Poll::Pending => {
                *polled_flag = true;
                None
            }
        }
    }

    // Resume a pinned pipe directly, without entering socket dispatch or
    // building a PollIo object. In particular the FIFO remains intact if
    // an address was invalidated by a sibling during the wait.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn retry_pipe(
        file: &Arc<crate::fs::pipefs::PipeFile>, raw: UserSliceRaw<u8>,
        task: &TaskControlBlock, cx: &mut core::task::Context<'_>,
    ) -> Poll<SysResult> {
        match file.retry_read(task, cx.waker(), raw) {
            Poll::Ready(r) => {
                if matches!(r, Ok(n) if n != 0) && fanotify::has_groups() {
                    let file: Arc<dyn File> = file.clone();
                    fanotify::emit(&file, fanotify::ACCESS);
                }
                task.set_running();
                Poll::Ready(r.map(|n| n as isize))
            }
            Poll::Pending => Self::check_interrupted(task),
        }
    }

    // A registered poll operation owns the original file, not a live
    // user reference. Another thread may have replaced a VMA or forked
    // while we slept. Each new poll must revalidate the original range
    // before the FIFO can consume or publish bytes.
    #[cfg(not(feature = "smp"))]
    #[inline]
    fn poll_registered(&mut self, task: &TaskControlBlock, cx: &mut core::task::Context<'_>) -> Poll<Result<usize, SysError>> {
        let (file, raw, write) = match self {
            Self::Read(f, user, _) => (f, user.raw, false),
            Self::Write(f, user, _) => (f, user.raw, true),
            _ => unreachable!(),
        };
        if let Some(n) = resume_pages(task, file.as_ref(), raw, write) {
            return Poll::Ready(Ok(n));
        }
        // A sibling may have set SO_RCVTIMEO since the original
        // registration. That setting affects new calls. Continue the
        // already registered poll on its original loopback socket.
        let io = file.poll_io().or_else(|| {
            use crate::net::socket::{Sock, Socket};
            let socket = file.downcast_ref::<Socket>()?;
            if matches!(&socket.sk, Sock::TCP(tcp) if tcp.is_loopback()) {
                Some(socket as &dyn crate::fs::vfs::file::PollIo)
            } else { None }
        }).ok_or(SysError::EIO)?;
        if write {
            let src = raw.ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
            io.poll_write(cx, src.to_ref())
        } else {
            let dst = raw.ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
            io.poll_read(cx, dst.to_mut())
        }
    }

    // UP start_stream already installed the running task's waker. Publish
    // sleep before checking for a signal, without polling the FIFO twice.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn arm_registered(task: &TaskControlBlock) -> Poll<SysResult> {
        task.set_interruptable();
        Self::check_interrupted(task)
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    fn check_interrupted(task: &TaskControlBlock) -> Poll<SysResult> {
        if task.signal_work.load(core::sync::atomic::Ordering::Acquire) && stream_interrupted(task) {
            task.set_running();
            Poll::Ready(Err(SysError::EINTR))
        } else {
            Poll::Pending
        }
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn retry_registered(&mut self, task: &TaskControlBlock, cx: &mut core::task::Context<'_>)
        -> Poll<SysResult>
    {
        // Data or a completed write wins over a simultaneous signal.
        let result = match self {
            Self::PipeRead(file, raw) => return Self::retry_pipe(file, *raw, task, cx),
            Self::SocketRead(file, ptr, cap) =>
                super::net::poll_local_recv(file.as_ref(), *ptr, *cap, cx.waker()),
            Self::SocketWrite(file, ptr, len) =>
                super::net::poll_local_send(file.as_ref(), *ptr, *len, cx),
            _ => self.poll_registered(task, cx).map(|r| self.complete(r)),
        };
        if result.is_ready() {
            task.set_running();
            result
        } else {
            Self::check_interrupted(task)
        }
    }

    // A local UDP wake may come from a signal, the peer, or the NIC.
    // Restore task state before accessing userspace or entering recv_flags.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn finish_datagram_wait(&self) -> Option<SysResult> {
        let Self::Datagram(socket, ptr, cap, name, namelen) = self else { unreachable!() };
        let interrupted = crate::net::udp::check_socket_signal();
        current_task().unwrap().set_running();
        if let Err(e) = interrupted { return Some(Err(e)); }
        super::net::take_datagram(socket, *ptr, *cap, *name, *namelen)
    }

    pub(crate) async fn resume(mut self) -> SysResult {
        #[cfg(not(feature = "smp"))]
        if matches!(&self, Self::Read(_, _, true) | Self::Write(_, _, true) | Self::PipeRead(..)) {
            let mut initial = true;
            return poll_fn(move |cx| {
                let task = current_task().unwrap();
                if initial {
                    initial = false;
                    Self::arm_registered(task)
                } else {
                    self.retry_registered(task, cx)
                }
            }).await;
        }
        #[cfg(not(feature = "smp"))]
        if let Self::Datagram(socket, ptr, cap, name, namelen) = self {
            // Do not hold a borrow of the current processor across a yield.
            current_task().unwrap().set_interruptable();
            let mut result = crate::net::udp::check_socket_signal();
            if result.is_ok() {
                crate::utils::suspend_now().await;
                result = crate::net::udp::check_socket_signal();
            }
            current_task().unwrap().set_running();
            result?;
            return super::net::resume_datagram(socket, ptr, cap, name, namelen).await;
        }
        let result = match &mut self {
            #[cfg(not(feature = "smp"))]
            Self::Datagram(..) | Self::PipeRead(..) => unreachable!(),
            Self::Sent(bytes) => {
                crate::utils::yield_now().await;
                return Ok(*bytes as isize);
            }
            #[cfg(not(feature = "smp"))]
            Self::SocketWrite(file, ptr, len) => {
                return read_with_signals(poll_fn(|cx| {
                    super::net::poll_local_send(file.as_ref(), *ptr, *len, cx)
                })).await;
            }
            #[cfg(not(feature = "smp"))]
            Self::SocketRead(file, ptr, cap) => {
                return read_with_signals(poll_fn(|cx| {
                    super::net::poll_local_recv(file.as_ref(), *ptr, *cap, cx.waker())
                })).await;
            }
            Self::Read(file, user, _) => {
                let file = &*file;
                if let Some(io) = file.poll_io() {
                    read_with_signals(poll_fn(move |cx| {
                        let task = current_task().unwrap();
                        let buf = user.raw.ensure_write(&mut task.get_vm_space().lock())
                            .ok_or(SysError::EFAULT)?;
                        io.poll_read(cx, buf.to_mut())
                    })).await
                } else if let Some(udp) = udp_file(file.as_ref()) {
                    // No userspace borrow may survive a socket wait. The
                    // immediate path in start_stream still copies directly.
                    let (ptr, cap) = user.raw.range();
                    let mut packet = vec![0u8; cap.min(65535)];
                    let (n, _) = read_with_signals(udp.recv(&mut packet)).await?;
                    if n != 0 {
                        let task = current_task().unwrap();
                        let buf = UserSliceRaw::new(ptr as *mut u8, n)
                            .ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
                        crate::utils::fast_copy(buf.to_mut(), &packet[..n]);
                    }
                    Ok(n)
                } else {
                    read_with_signals(file.read(user.to_mut())).await
                }
            }
            Self::Write(file, user, _) => {
                let file = &*file;
                if let Some(io) = file.poll_io() {
                    read_with_signals(poll_fn(move |cx| {
                        let task = current_task().unwrap();
                        let buf = user.raw.ensure_read(&mut task.get_vm_space().lock())
                            .ok_or(SysError::EFAULT)?;
                        io.poll_write(cx, buf.to_ref())
                    })).await
                } else if let Some(udp) = udp_file(file.as_ref()) {
                    let bytes = user.to_ref();
                    if bytes.len() > 65507 { return Err(SysError::EMSGSIZE); }
                    // Slow sends may wait on NIC capacity or reschedule.
                    // Do not retain a reference to the sender's user VMA.
                    let packet = bytes.to_vec();
                    read_with_signals(udp.send(&packet)).await
                } else {
                    read_with_signals(file.write(user.to_ref())).await
                }
            }
        };
        self.complete(result)
    }
}

#[cfg(not(feature = "smp"))]
#[inline]
fn resume_pages(task: &TaskControlBlock, file: &dyn File, raw: UserSliceRaw<u8>, write: bool) -> Option<usize> {
    let (addr, len) = raw.range();
    if len < 4 * PAGE_SIZE || len % PAGE_SIZE != 0 || (write && addr % PAGE_SIZE != 0) { return None; }
    try_large_stream(task, file, addr, len, write)
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn try_large_stream(task: &TaskControlBlock, file: &dyn File, ptr: usize, len: usize, write: bool)
    -> Option<usize>
{
    use crate::net::socket::{Sock, Socket};
    if ptr >= Constant::USER_ADDR_SPACE.end || len > Constant::USER_ADDR_SPACE.end - ptr
        || Arc::strong_count(task.get_vm_space()) != 1 {
        return None;
    }
    if let Some(pipe) = file.downcast_ref::<crate::fs::pipefs::PipeFile>() {
        return pipe.transfer_pages(&mut task.get_vm_space().lock(), ptr, len, write);
    }
    if ptr % PAGE_SIZE != 0 { return None; }
    let Socket { sk: Sock::TCP(tcp), .. } = file.downcast_ref::<Socket>()? else { return None; };
    tcp.try_stream_pages(&mut task.get_vm_space().lock(), ptr, len, write)
}

// Pipe tokens are usually followed by a blocking read. Avoid moving a
// general StreamIo through start_stream on the immediate half. A miss
// must not change the FIFO, consume data or register a waker.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn small_pipe(task: &TaskControlBlock, fd: usize, addr: usize,
    n: usize, write: bool)
    -> Option<core::ops::ControlFlow<isize, (Arc<crate::fs::pipefs::PipeFile>, UserSliceRaw<u8>)>>
{
    if n.wrapping_sub(1) >= 8 || fanotify::has_groups() { return None; }
    let table = task.fd_table.lock();
    let file = table.get_file_ref(fd).ok()?;
    let pipe = file.short_pipe(write)?;
    let mut vm = task.get_vm_space().lock();
    if !vm.resident_socket_span(addr, n, !write) { return None; }
    if write {
        // SAFETY: a readable user span, guarded until the last load.
        let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, n) };
        pipe.send_word(bytes).then_some(core::ops::ControlFlow::Break(n as isize))
    } else {
        let waker = task.waker_ref();
        let w = waker.as_ref()?;
        // SAFETY: all bytes are writable, including across a page edge.
        let dst = unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, n) };
        Some(match pipe.read_bytes(w, dst) {
            Poll::Ready(r) => core::ops::ControlFlow::Break(
                r.map(|n| n as isize).unwrap_or_else(|e| -e.code())),
            Poll::Pending => {
                // The table guard pins this exact description until the
                // reader owns its reference. No VM guard escapes the call.
                let raw = UserSliceRaw::new(addr as *const u8, n);
                let file = pipe.pin_reader().expect("live pipe description");
                core::ops::ControlFlow::Continue((file, raw))
            }
        })
    }
}

#[inline]
pub(crate) fn start_stream(task: &TaskControlBlock, fd: usize, ptr: usize, len: usize,
    write: bool) -> Result<core::ops::ControlFlow<isize, StreamIo>, SysError> {
    if !cfg!(feature = "smp") {
        // Single-core: borrow the file through the first poll. Only pending
        // operations need an owned reference and a retained user slice.
        if !fanotify::has_groups() {
            use core::ops::ControlFlow::{Break, Continue};
            let table = task.fd_table.lock();
            let file = table.get_file_ref(fd)?;
            use crate::fs::vfs::file::StreamTarget;
            let target = file.checked_stream(write)?;
            if len == 0 {
                return Ok(Break(0));
            }
            let io = match target {
                StreamTarget::Null(_) => {
                    // A discard write still validates the entire source.
                    // Keep the same destination check for an EOF read.
                    let raw = UserSliceRaw::new(ptr as *mut u8, len);
                    let mut vm = task.get_vm_space().lock();
                    if write {
                        raw.ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
                        // Discard has no offset, timestamp or data side effects.
                        // Any change of address space, descriptor or observer
                        // requires another full entry before the next write.
                        #[cfg(not(feature = "smp"))]
                        {
                            let hint = &mut task.get_trap_cx().repeat;
                            hint.fd_or_signo = fd;
                            hint.kind = hal::trap::Repeat::DISCARD;
                        }
                        return Ok(Break(len as isize));
                    }
                    raw.ensure_write(&mut vm).ok_or(SysError::EFAULT)?;
                    return Ok(Break(0));
                }
                StreamTarget::ZeroRead(file, inode) => {
                    let dst = UserSliceRaw::new(ptr as *mut u8, len)
                        .ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
                    #[cfg(not(feature = "smp"))]
                    let tick = crate::timer::get_coarse_time_ticks();
                    let n = inode.read_stream(dst.to_mut());
                    file.set_pos(file.pos() + n);
                    #[cfg(not(feature = "smp"))]
                    if n == 1 {
                        let vm = task.get_vm_space().lock();
                        if let Some(address) = vm.repeat_word(ptr, n, true) {
                            // The open description remains owned by this fd.
                            // atime is unchanged only within this coarse tick.
                            let hint = &mut task.get_trap_cx().repeat;
                            hint.fd_or_signo = fd;
                            hint.address = address;
                            hint.extra = file.file_inner().offset.as_ptr() as usize;
                            hint.data[0] = tick;
                            hint.kind = hal::trap::Repeat::ZERO;
                        }
                    }
                    return Ok(Break(n as isize));
                }
                StreamTarget::Immediate(io) => {
                    #[cfg(not(feature = "smp"))]
                    if len <= PAGE_SIZE {
                        if !write && file.as_tmp_file().is_some() {
                            if let Some(n) = try_cache_read(task, fd, file.as_ref(), ptr, len, false) {
                                return Ok(Break(n));
                            }
                        }
                        if let Some(ext) = file.downcast_ref::<crate::fs::ext4::Ext4File>() {
                            if let Some(n) = ext.try_initial(task, fd, ptr, len, None, write) {
                                return Ok(Break(n));
                            }
                        }
                    }
                    // A whole-page read into a single-owner anonymous
                    // buffer can install immutable zero pages. Both the
                    // source proof and the VM changes precede any &mut [u8].
                    #[cfg(not(feature = "smp"))]
                    if !write && (4 * PAGE_SIZE..=32 * PAGE_SIZE).contains(&len)
                        && (ptr | len) % PAGE_SIZE == 0
                    {
                        if let Some(tmp) = file.as_tmp_file() {
                            let pos = file.pos();
                            let space = task.get_vm_space();
                            if Arc::strong_count(space) == 1
                                && tmp.readable_cache().is_some_and(|c| c.zero_span(pos, len))
                                && space.lock().receive_zeroes(ptr, len).is_some()
                            {
                                file.set_pos(pos + len);
                                return Ok(Break(len as isize));
                            }
                        }
                    }
                    // No page transfer or wakeup is possible. Release the
                    // VM lock before the file operation, as for poll_io.
                    let raw = UserSliceRaw::new(ptr as *mut u8, len);
                    let n = if write {
                        let src = raw.ensure_read(&mut task.get_vm_space().lock())
                            .ok_or(SysError::EFAULT)?;
                        io.write_now(src.to_ref())?
                    } else {
                        let dst = raw.ensure_write(&mut task.get_vm_space().lock())
                            .ok_or(SysError::EFAULT)?;
                        io.read_now(dst.to_mut())?
                    };
                    #[cfg(not(feature = "smp"))]
                    if n == len && n <= PAGE_SIZE {
                        if let Some(ext) = file.downcast_ref::<crate::fs::ext4::Ext4File>() {
                            ext.arm_io(task, fd, ptr, len, write);
                        }
                    }
                    return Ok(Break(n as isize));
                }
                StreamTarget::Pipe(pipe) => {
                    #[cfg(not(feature = "smp"))]
                    if len >= 4 * PAGE_SIZE && len % PAGE_SIZE == 0 && (!write || ptr % PAGE_SIZE == 0)
                        && ptr < Constant::USER_ADDR_SPACE.end && len <= Constant::USER_ADDR_SPACE.end - ptr
                        && Arc::strong_count(task.get_vm_space()) == 1
                    {
                        let mut vm = task.get_vm_space().lock();
                        if let Some(n) = pipe.transfer_pages(&mut vm, ptr, len, write) {
                            return Ok(Break(n as isize));
                        }
                        if !write && ptr % PAGE_SIZE != 0 {
                            if let Some(w) = task.waker_ref().as_ref() {
                                if pipe.wait_shifted(&vm, ptr, len, w) {
                                    let raw = UserSliceRaw::new(ptr as *mut u8, len);
                                    return Ok(Continue(StreamIo::PipeRead(pipe.pin_reader()?, raw)));
                                }
                            }
                        }
                    }
                    // Dispatch without probing socket types or building
                    // a Context. The sleeping operation still pins the
                    // original description and rechecks the VA on wake.
                    let raw = UserSliceRaw::new(ptr as *mut u8, len);
                    let waker = task.waker_ref();
                    return if write {
                        let user = raw.ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
                        if let Some(w) = waker.as_ref() {
                            if let Poll::Ready(n) = pipe.write_bytes(w, user.to_ref()) {
                                return Ok(Break(n? as isize));
                            }
                        }
                        Ok(Continue(StreamIo::Write(file.clone(), user, waker.is_some())))
                    } else {
                        let user = raw.ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
                        if let Some(w) = waker.as_ref() {
                            if let Poll::Ready(n) = pipe.read_bytes(w, user.to_mut()) {
                                return Ok(Break(n? as isize));
                            }
                            #[cfg(not(feature = "smp"))]
                            return Ok(Continue(StreamIo::PipeRead(pipe.pin_reader()?, raw)));
                        }
                        Ok(Continue(StreamIo::Read(file.clone(), user, waker.is_some())))
                    };
                }
                StreamTarget::Deferred(io) => io,
            };
            return start_deferred(task, file, io, ptr, len, write);
        }
    }
    start_pinned(task, fd, ptr, len, write)
}

#[inline(never)]
fn start_deferred(task: &TaskControlBlock, file: &Arc<dyn File>,
    io: Option<&dyn crate::fs::vfs::file::PollIo>, ptr: usize, len: usize, write: bool)
    -> Result<core::ops::ControlFlow<isize, StreamIo>, SysError>
{
    use core::ops::ControlFlow::{Break, Continue};
    // Avoid creating a borrowed userspace slice before a
    // potential remap. All other cases use normal stream I/O.
    #[cfg(not(feature = "smp"))]
    if len >= 4 * PAGE_SIZE && (ptr | len) & (PAGE_SIZE - 1) == 0 {
        if let Some(n) = try_large_stream(task, file.as_ref(), ptr, len, write) {
            return Ok(Break(n as isize));
        }
    }
    #[cfg(not(feature = "smp"))]
    if len >= 5 * PAGE_SIZE && ptr & (PAGE_SIZE - 1) == 0 {
        if let Some(udp) = udp_file(file.as_ref()) {
            if let Some((n, must_yield)) = udp.transfer_datagram(task, ptr, len, write) {
                if must_yield { return Ok(Continue(StreamIo::Sent(n))); }
                return Ok(Break(n as isize));
            }
        }
    }
    let raw = UserSliceRaw::new(ptr as *mut u8, len);
    let waker = task.waker_ref();
    let ready = io.zip(waker.as_ref());
    if write {
        let user = raw.ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
        if let Some((io, w)) = ready {
            if let Poll::Ready(res) = io.poll_write(&mut core::task::Context::from_waker(w), user.to_ref()) {
                return Ok(Break(res? as isize));
            }
        } else if let Some(udp) = udp_file(file.as_ref()) {
            if let Some(must_yield) = udp.try_connected_write(user.to_ref()) {
                if must_yield { return Ok(Continue(StreamIo::Sent(len))); }
                return Ok(Break(len as isize));
            }
        }
        Ok(Continue(StreamIo::Write(file.clone(), user, ready.is_some())))
    } else {
        let user = raw.ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
        if let Some((io, w)) = ready {
            if let Poll::Ready(res) = io.poll_read(&mut core::task::Context::from_waker(w), user.to_mut()) {
                return Ok(Break(res? as isize));
            }
        } else if let Some(udp) = udp_file(file.as_ref()) {
            if let Some((n, _)) = udp.try_loopback_recv(user.to_mut(), len) {
                return Ok(Break(n as isize));
            }
        }
        Ok(Continue(StreamIo::Read(file.clone(), user, ready.is_some())))
    }
}

#[inline(never)]
fn start_pinned(task: &TaskControlBlock, fd: usize, ptr: usize, len: usize, write: bool)
    -> Result<core::ops::ControlFlow<isize, StreamIo>, SysError>
{
    let file = task.with_fd_table(|table| {
        if write { table.get_writable_file(fd) } else { table.get_readable_file(fd) }
    })?;
    if len == 0 {
        return Ok(core::ops::ControlFlow::Break(0));
    }
    let raw = UserSliceRaw::new(ptr as *mut u8, len);
    let mut op = {
        let mut vm = task.get_vm_space().lock();
        if write {
            StreamIo::Write(file, raw.ensure_read(&mut vm).ok_or(SysError::EFAULT)?, false)
        } else {
            StreamIo::Read(file, raw.ensure_write(&mut vm).ok_or(SysError::EFAULT)?, false)
        }
    };
    if let Some(waker) = task.waker_ref().as_ref() {
        if let Some(result) = op.try_now(&mut core::task::Context::from_waker(waker)) {
            return result.map(core::ops::ControlFlow::Break);
        }
    }
    Ok(core::ops::ControlFlow::Continue(op))
}

/// syscall: close
pub fn sys_close(fd: usize) -> SysResult {
    close_from(current_task().unwrap(), fd)
}

#[inline]
pub(crate) fn close_from(task: &TaskControlBlock, fd: usize) -> SysResult {
    log::debug!("[sys_close]: close on fd: {}", fd);
    let file = task.with_mut_fd_table(|table| {
        table.take_file(fd)
            .map(|info| info.file).ok_or(SysError::EBADF)
    })?;
    if fanotify::has_groups() {
        if Arc::strong_count(&file) == 1 {
            let event = if file.writable() { fanotify::CLOSE_WRITE } else { fanotify::CLOSE_NOWRITE };
            fanotify::emit(&file, event);
        }
    } else {
        #[cfg(not(feature = "smp"))]
        crate::fs::tmpfs::file::TmpFile::recycle_closed(file);
    }
    Ok(0)
}

/// syscall: lseek
pub fn sys_lseek(fd: usize, offset: isize, whence: usize) -> SysResult {
    seek_from(current_task().unwrap(), fd, offset, whence)
}

#[inline]
pub(crate) fn seek_from(task: &TaskControlBlock, fd: usize, offset: isize, whence: usize) -> SysResult {
    #[derive(FromRepr)]
    #[repr(usize)]
    enum Whence {
        SeekSet = 0,
        SeekCur = 1,
        SeekEnd = 2,
        SeekData = 3,
        SeekHole = 4,
    }
    // No wait, descriptor mutation or size lookup for an absolute seek.
    // Borrow the open description so dup aliases still see the same offset.
    #[cfg(not(feature = "smp"))]
    if whence == 0 {
        return task.with_fd_table(|t| {
            let file = t.get_file_ref(fd)?;
            if offset < 0 { return Err(SysError::EINVAL); }
            file.seek(SeekFrom::Start(offset as u64)).map(|n| n as isize)
        });
    }
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let whence = Whence::from_repr(whence).ok_or(SysError::EINVAL)?;
    let ret = match whence {
        Whence::SeekSet => {
            if offset < 0 {
                return Err(SysError::EINVAL);
            }
            file.seek(SeekFrom::Start(offset as u64))?
        }
        Whence::SeekCur => file.seek(SeekFrom::Current(offset as i64))?,
        Whence::SeekEnd => file.seek(SeekFrom::End(offset as i64))?,
        Whence::SeekData | Whence::SeekHole => {
            if offset < 0 {
                return Err(SysError::ENXIO);
            }
            let inode = file.inode()?;
            let tmpfs = inode.downcast_ref::<TmpInode>().ok_or(SysError::EINVAL)?;
            let next = tmpfs.seek_extent(offset as usize, matches!(whence, Whence::SeekData))?;
            file.set_pos(next);
            next
        }
    };
    log::debug!("[sys_lseek]: ret: {}, file: {}", ret, fd);
    Ok(ret as isize)
}

/// syscall: getcwd
/// The getcwd() function copies an absolute pathname of 
/// the current working directory to the array pointed to by buf, 
/// which is of length size.
/// On success, these functions return a pointer to 
/// a string containing the pathname of the current working directory. 
/// In the case getcwd() and getwd() this is the same value as buf.
/// On failure, these functions return NULL, 
/// and errno is set to indicate the error. 
/// The contents of the array pointed to by buf are undefined on error.
pub fn sys_getcwd(buf: usize, len: usize) -> SysResult {
    let task = current_task().unwrap();
    
    task.with_cwd(|cwd| {
        let path = cwd.path();
        if len < path.len() + 1 {
            info!("[sys_getcwd]: buf len too small to recv path");
            return Err(SysError::ERANGE);
        } else {
            if buf == 0 {
                return Err(SysError::EFAULT);
            }
            if (len as isize) < 0 {
                return Err(SysError::EINVAL);
            }
            let new_buf = UserSliceRaw::new(buf as *mut u8, len)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            new_buf.to_mut()[path.len()..].fill(0 as u8);
            new_buf.to_mut()[..path.len()].copy_from_slice(path.as_bytes());
            return Ok((path.len() + 1) as isize);
        }
    })
}

/// syscall: dup
pub fn sys_dup(old_fd: usize) -> SysResult {
    log::debug!("dup old fd: {}", old_fd);
    let task = current_task().unwrap();
    let new_fd = task.with_mut_fd_table(|table| table.dup_no_flag(old_fd))?;
    Ok(new_fd as isize)
}

/// syscall: dup3
pub fn sys_dup3(old_fd: usize, new_fd: usize, flags: u32) -> SysResult {
    log::debug!("dup3: old_fd = {}, new_fd = {}", old_fd, new_fd);
    let task = current_task().unwrap();
    let flags = OpenFlags::from_bits(flags as i32).ok_or(SysError::EINVAL)?;
    if old_fd == new_fd || !(flags - OpenFlags::O_CLOEXEC).is_empty() {
        return Err(SysError::EINVAL);
    }
    let new_fd = task.with_mut_fd_table(|table| table.dup3(old_fd, new_fd, flags.into()))?;
    Ok(new_fd as isize)
}

/// Create an unnamed tmpfs inode whose lifetime follows its open descriptors and VMAs.
pub fn sys_memfd_create(name: *const u8, flags: u32) -> SysResult {
    const CLOEXEC: u32 = 1;
    const ALLOW_SEALING: u32 = 2;
    const HUGETLB: u32 = 4;
    if flags & HUGETLB != 0 {
        return Err(SysError::EOPNOTSUPP);
    }
    if flags & !(CLOEXEC | ALLOW_SEALING) != 0 {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    if name.is_null() {
        return Err(SysError::EFAULT);
    }
    let mut vm = task.get_vm_space().lock();
    let raw_name = UserPtrRaw::new(name).cstr_slice_with_limit(&mut vm, 250)
        .map_err(|err| if err == SysError::ENAMETOOLONG { SysError::EINVAL } else { err })?;
    let visible_name = alloc::format!("/memfd:{} (deleted)", String::from_utf8_lossy(raw_name.to_ref()));
    drop(raw_name);
    drop(vm);
    let fs = crate::fs::clone_filesystem("tmpfs").ok_or(SysError::ENODEV)?;
    let sb = fs.get_sb("/tmp").ok_or(SysError::ENODEV)?;
    let inode = TmpInode::new_memfd(Arc::downgrade(&sb), flags & ALLOW_SEALING != 0);
    inode.inode_inner().set_uid(task.euid() as u32);
    inode.inode_inner().set_gid(task.egid() as u32);
    inode.inode_inner().set_nlink(0);
    let dentry = crate::fs::tmpfs::dentry::TmpDentry::new(&visible_name, None);
    dentry.set_inode(inode);
    let file = dentry.open(OpenFlags::O_RDWR).ok_or(SysError::EIO)?;
    file.set_flags(OpenFlags::O_RDWR);
    let fd_flags = if flags & CLOEXEC != 0 { FdFlags::CLOEXEC } else { FdFlags::empty() };
    let fd = task.with_mut_fd_table(|table| {
        let fd = table.alloc_fd()?;
        table.put_file(fd, FdInfo { file, flags: fd_flags })?;
        Ok::<usize, SysError>(fd)
    })?;
    Ok(fd as isize)
}

/// An absent name in a resident tmpfs directory needs no negative dentry
/// round trip. Keep the ordinary path for existing entries, aliases, watches,
/// special flags and all operations that can suspend or race another CPU.
#[cfg(not(feature = "smp"))]
fn create_resident_file(
    task: &TaskControlBlock, path: &str, flags: OpenFlags, mode: u32,
) -> Result<Option<Arc<dyn File>>, SysError> {
    let Some((prefix, name)) = split_parent(path) else { return Ok(None); };
    if !prefix.starts_with('/') || prefix.len() > 128 || name.is_empty()
        || name == "." || name == ".." {
        return Ok(None);
    }
    let Some(parent) = dentry::resident_parent(prefix) else { return Ok(None); };
    create_in_parent(task, &parent, dentry::Component::Name(name), flags, mode)
}

#[cfg(not(feature = "smp"))]
#[inline]
fn create_in_parent(
    task: &TaskControlBlock, parent: &Arc<dyn Dentry>, component: dentry::Component<'_>,
    flags: OpenFlags, mode: u32,
) -> Result<Option<Arc<dyn File>>, SysError> {
    let Some((name, number)) = component.for_create() else { return Ok(None); };
    let parent_entry = parent.dentry_inner();
    let mut slot = parent_entry.children.lock();
    if slot.is_none() {
        *slot = Some(dentry::ChildMap::for_create(number)?);
    }
    let map = slot.as_mut().unwrap();
    if let Some(i) = number {
        if map.prepare_number(i) {
            let Some(vacant) = map.vacancy(i, name) else { return Ok(None); };
            let Some((child, file)) = open_new_leaf(task, parent, parent_entry,
                name, flags, mode, None)? else { return Ok(None); };
            vacant.publish(child);
            return Ok(Some(file));
        }
    }
    create_named(task, parent, parent_entry, map, name, flags, mode)
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn create_named(task: &TaskControlBlock, parent: &Arc<dyn Dentry>, parent_entry: &dentry::DentryInner,
    map: &mut dentry::ChildMap, name: &str, flags: OpenFlags, mode: u32,
) -> Result<Option<Arc<dyn File>>, SysError> {
    use hashbrown::hash_map::RawEntryMut;
    let names = &mut map.names;
    if names.len() == names.capacity() {
        if names.contains_key(name) { return Ok(None); }
        names.try_reserve(1).map_err(|_| SysError::ENOMEM)?;
    }
    let hash = dentry::name_hash(name.as_bytes());
    let RawEntryMut::Vacant(entry) = names.raw_entry_mut().from_hash(hash, |key| key.matches_name(name))
        else { return Ok(None); };
    let mut key = None;
    let Some((child, file)) = open_new_leaf(task, parent, parent_entry,
        name, flags, mode, Some(&mut key))? else { return Ok(None); };
    entry.insert_hashed_nocheck(hash, key.unwrap(), child);
    Ok(Some(file))
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn open_new_leaf(task: &TaskControlBlock, parent: &Arc<dyn Dentry>, parent_entry: &dentry::DentryInner,
    name: &str, flags: OpenFlags, mode: u32, map_key: Option<&mut Option<dentry::EntryName>>,
) -> Result<Option<(Arc<crate::fs::tmpfs::dentry::TmpDentry>, Arc<dyn File>)>, SysError> {
    if !crate::mm::allocator::heap_allocator::metadata_headroom() {
        return Err(SysError::ENOMEM);
    }
    // Resident tmpfs parents store the inode directly. Borrow it during
    // construction instead of upgrading a second reference for each open.
    let parent_inode = parent_entry.inode.lock();
    let Some(dir) = parent_inode.as_deref().ok_or(SysError::ENOENT)?.as_tmp() else { return Ok(None); };
    let (mode, gid) = creation_attrs(task, mode, InodeMode::FILE, dir);
    let key = dentry::EntryName::from(name);
    // Only the hash table needs a second owner of the name.
    if let Some(slot) = map_key { *slot = Some(key.clone()); }
    let (child, inode, mount) = dir.create_open(mode, task.euid() as u32, gid, key, parent)?;
    drop(parent_inode);
    let file = crate::fs::tmpfs::file::TmpFile::open_leaf(child.clone(), flags, inode, mount)?;
    Ok(Some((child, file)))
}

/// The synchronous UP caller only reads an aligned window on one
/// verified page. Borrow under the VM lock and return owned values,
/// never an address or slice into the task. No user task can mutate
/// the inputs or change the PTE during this callback.
#[cfg(not(feature = "smp"))]
#[inline(always)]
fn cached_window<T>(task: &TaskControlBlock, pathname: *const u8,
    consume: impl FnOnce(&[u64; 8]) -> Option<T>) -> Result<Option<T>, SysError>
{
    let addr = pathname as usize;
    if addr == 0 || addr & 7 != 0 || (addr & (PAGE_SIZE - 1)) > PAGE_SIZE - 64 {
        return Ok(None);
    }
    let mut vm = task.get_vm_space().lock();
    vm.ensure_read_page(addr).map_err(|_| SysError::EFAULT)?;
    let _sum = SumGuard::new();
    // Neither callback can wait or reenter VM. The component is copied
    // before consulting any child or retiring its private data pages.
    Ok(consume(unsafe { &*pathname.cast::<[u64; 8]>() }))
}

// The resident vector is entered with interrupts masked. Its only
// continuations are a completed syscall or a side-effect-free miss.
// Nothing can reschedule, map pages, wait for I/O or enter a driver.
// The full handler owns all other descriptors, retries, faults and errors.
// Safety: the assembly entry supplies the live trap frame's recipe. The
// sixth user argument stays in its saved register slot, including for sockets.
#[unsafe(no_mangle)]
unsafe extern "C" fn __alpha_resident_io(a0: usize, a1: usize, a2: usize, a3: usize,
    nr: usize, recipe: *mut hal::trap::Repeat) -> isize
{
    #[cfg(feature = "smp")]
    { let _ = (a0, a1, a2, a3, nr, recipe); -1 }
    #[cfg(not(feature = "smp"))]
    {
        if unsafe { (*recipe).kind } == hal::trap::Repeat::TMP_OPEN {
            return staged_tmp(a0, a1, a2, nr, unsafe { &mut *recipe });
        }
        if nr == super::SyscallId::SYSCALL_OPENAT as usize {
            // A staged descriptor, another active recipe or a non-create
            // open must take the normal trap before any namespace change.
            if unsafe { (*recipe).kind } != 0 { return -1; }
            let Some(task) = current_task() else { return -1; };
            return resident_create(task, unsafe { &mut *recipe }, a1,
                OpenFlags::from_bits_truncate(a2 as i32), a3 as u32);
        }
        if nr == super::SyscallId::SYSCALL_WRITEV as usize {
            // No other recipe authorizes accesses through the saved array.
            return unsafe { repeat_append(a0, a1, a2, &*recipe) }.unwrap_or(-1);
        }
        // unlinkat has its own callback on both architectures.
        // Never borrow the frame across a fallback that accesses it via
        // current_task. Scalar transfers use the pointer directly.
        if matches!(nr, 63 | 64 | 67 | 68)
            && unsafe { (*recipe).kind } == hal::trap::Repeat::FILE_IO
        {
            return resident_scalar(a0, a1, a2, a3, nr, unsafe { &mut *recipe });
        }
        if nr == super::SyscallId::SYSCALL_BRK as usize {
            return resident_brk(a0);
        }
        resident_descriptor(a0, a1, a2, a3, nr)
    }
}

// Safety: only the active UP resident entry can call this. The descriptor
// table pins the same open file until the next full trap. No file operation,
// PTE edit, IRQ or scheduling can intervene. The array contents, including
// lengths, can change between calls. Recheck every field before using any
// saved span. Never allocate, promote or touch an aliased page on a hit.
#[cfg(not(feature = "smp"))]
#[inline(never)]
unsafe fn repeat_append(fd: usize, ptr: usize, count: usize, h: &hal::trap::Repeat)
    -> Option<isize>
{
    if h.kind != hal::trap::Repeat::TMP_IOV || fd != h.fd_or_signo
        || ptr != h.address || count != 2 { return None; }
    // SAFETY: the complete aligned two-element array and nonempty input
    // slices were validated by vector_pair in this same UP slice.
    let array = ptr as *const IoVec;
    let a = unsafe { array.read_volatile() };
    let b = unsafe { array.add(1).read_volatile() };
    if a.base != h.data[0] || a.len != h.data[1] ||
        b.base != h.data[2] || b.len != h.data[3] { return None; }
    let file = unsafe { &*(h.extra as *const crate::fs::tmpfs::file::TmpFile) };
    if a.len + b.len > PAGE_SIZE - (file.pos() % PAGE_SIZE) { return None; }
    let left = unsafe { core::slice::from_raw_parts(a.base as *const u8, a.len) };
    let right = unsafe { core::slice::from_raw_parts(b.base as *const u8, b.len) };
    file.try_append_pair(left, right).map(|n| n as isize)
}

// Keep scalar transfers off the descriptor/VM fallback stack. The trap
// admitted only read, write, pread and pwrite on a live FILE_IO recipe.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn resident_scalar(fd: usize, address: usize, len: usize, arg: usize, nr: usize,
    hint: &mut hal::trap::Repeat) -> isize
{
    if fd != hint.fd_or_signo || address != hint.address || len != hint.data[0] { return -1; }
    if hint.data[4] != 0 {
        // Vector recipes store iovec translations in the same words.
        if nr != super::SyscallId::SYSCALL_READ as usize || hint.data[1] != 0 { return -1; }
        // SAFETY: the fd pins both the page cache and its shared file
        // position until the next full trap. A seek only updates the latter.
        let cache = unsafe { &*(hint.data[4] as *const crate::fs::page::cache::PageCache) };
        let offset = unsafe { &*(hint.data[2] as *const core::sync::atomic::AtomicUsize) };
        let pos = offset.load(core::sync::atomic::Ordering::Relaxed);
        if unsafe { cache.repeat_read(pos, hint.extra, len, &mut hint.data[5..8]) }.is_none() {
            return -1;
        }
        offset.store(pos + len, core::sync::atomic::Ordering::Relaxed);
        return len as isize;
    }
    if (nr == 64 || nr == 68) as usize != hint.data[1] { return -1; }
    // SAFETY: only the scalar ext4 transfer records this variant. The
    // direction, address and length match its checked direct mapping.
    let ext = unsafe { &*(hint.data[3] as *const crate::fs::ext4::Ext4File) };
    unsafe { ext.repeat_transfer(hint.extra, len, arg, nr, &mut hint.data[5..10]) }.unwrap_or(-1)
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn resident_brk(addr: usize) -> isize {
    let Some(task) = current_task() else { return -1; };
    if task.get_trap_cx().repeat.kind != hal::trap::Repeat::HEAP_GROW { return -1; }
    task.get_vm_space().lock().try_grow_break(addr).map_or(-1, |p| p as isize)
}

// The trap vector dispatches unlinkat directly after preserving the same
// registers, trap state and kernel stack as for the generic callback.
// Safety: recipe is the live kernel-owned Repeat, never a user address.
#[unsafe(no_mangle)]
unsafe extern "C" fn __alpha_resident_unlink(_dirfd: usize, addr: usize, flags: usize,
    _a3: usize, _nr: usize, recipe: *mut hal::trap::Repeat) -> isize
{
    #[cfg(feature = "smp")]
    { let _ = (addr, flags, recipe); -1 }
    #[cfg(not(feature = "smp"))]
    {
        if flags != 0 { return -1; }
        // A staged open must first pass through the full trap and
        // publish its fd, including when unlinking a different name.
        resident_unlink(addr, unsafe { &mut *recipe })
    }
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn resident_unlink(addr: usize, hint: &mut hal::trap::Repeat) -> isize {
    // Only an ordinary resident syscall can supply a path window.
    if hint.kind != 0 { return -1; }
    if hint.address == 0 || addr.wrapping_sub(hint.address).rotate_right(3) > (PAGE_SIZE - 64) / 8 {
        let Some(base) = unlink_page(addr) else { return -1; };
        hint.address = base;
    }
    // SAFETY: the current UP task cannot switch or change mappings on
    // this vector. Both pages of a split window are checked on each use.
    let words = unsafe { &*(addr as *const [u64; 8]) };
    // unlink_private refuses interruptible callers. This UP vector
    // cannot yield to a topology writer. A miss returns through the
    // normal entry, which takes MOUNT_TOPOLOGY before looking up the name.
    if dentry::unlink_private(words, &mut hint.data[7]) { 0 } else { -1 }
}

// Look up the task only across page transitions. Do not borrow its
// trap context here: the resident entry already owns the recipe.
#[cfg(not(feature = "smp"))]
#[cold]
#[inline(never)]
fn unlink_page(addr: usize) -> Option<usize> {
    name_window(current_task()?, addr)
}

// Keep descriptor setup and indirect calls off the private unlink path.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn resident_descriptor(a0: usize, a1: usize, a2: usize, a3: usize, nr: usize) -> isize {
    use super::SyscallId::*;
    use crate::fs::tmpfs::file::TmpFile;
    // Arming checked scheduler, signal and fanotify state. All IRQs
    // leave this vector before touching any of those sources.
    let Some(task) = current_task() else { return -1; };
    // Sockets use their own entry. Only FILE_IO and an empty recipe
    // can proceed here. In particular LOCAL_IO must never close an fd.
    let hint = &mut task.get_trap_cx().repeat;
    if hint.kind == hal::trap::Repeat::FILE_IO {
        // Only readv needs to re-resolve a mutable descriptor array.
        if nr != SYSCALL_READV as usize || hint.data[1] != 2 || hint.data[4] == 0
            || a0 != hint.fd_or_signo || a1 != hint.address || a2 != hint.data[0]
        { return -1; }
        // SAFETY: the original live fd owns the cache and shared offset.
        let cache = unsafe { &*(hint.data[4] as *const crate::fs::page::cache::PageCache) };
        let offset = unsafe { &*(hint.data[2] as *const core::sync::atomic::AtomicUsize) };
        let pos = offset.load(core::sync::atomic::Ordering::Relaxed);
        // The last read may overwrite the array. A mismatch has no side
        // effects. Resolve it under the VM lock, just like the first call.
        let done = unsafe { repeat_vector(cache, pos, hint.extra, a2, &hint.data) }
            .or_else(|| {
                let vm = task.get_vm_space().lock();
                unsafe { read_cached_vector(&vm, cache, pos, hint.extra, a2, &mut hint.data) }
            });
        let Some(n) = done else { return -1; };
        offset.store(pos + n, core::sync::atomic::Ordering::Relaxed);
        return n as isize;
    }
    // Only kind zero can contain the private create/write/close state.
    if hint.kind != 0 { return -1; }
    if nr == SYSCALL_CLOSE as usize {
        // Only close of a real installed fd can change the first hole
        // during a kind-zero slice. Invalidate before touching the table.
        hint.data[2] = 0;
        return if TmpFile::close_cached(&mut task.fd_table.lock(), a0).is_some() { 0 } else { -1 };
    }
    if matches!(nr, 62..=64 | 67..=68) {
        let table = task.fd_table.lock();
        let Ok(file) = table.get_file_ref(a0) else { return -1; };
        if nr == SYSCALL_WRITE as usize {
            if let Some(tmp) = file.as_tmp_file() {
                // Other descriptions still check flags, offset, mount
                // and inode, even if the address was validated earlier.
                return first_tmp_write(task, hint, tmp, a1, a2);
            }
        }
        return file.downcast_ref::<crate::fs::ext4::Ext4File>()
            .and_then(|ext| ext.resident_op(task, a1, a2, a3, nr)).unwrap_or(-1);
    }
    -1
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn first_tmp_write(task: &TaskControlBlock, hint: &mut hal::trap::Repeat,
    tmp: &crate::fs::tmpfs::file::TmpFile, addr: usize, len: usize) -> isize
{
    let Some(bytes) = tmp_input(task, hint, addr, len) else { return -1; };
    if tmp.resident_first_write(bytes, hint.data[1], &mut hint.data) { len as isize } else { -1 }
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn tmp_input<'a>(task: &'a TaskControlBlock, hint: &mut hal::trap::Repeat,
    addr: usize, len: usize) -> Option<&'a [u8]>
{
    if len.wrapping_sub(1) >= 4 * PAGE_SIZE { return None; }
    // PTE edits, even COW faults in an otherwise identical buffer,
    // force the full handler. Mutable bytes are always copied again.
    if hint.extra != addr || addr == 0 || hint.data[0] != len {
        let vm = task.get_vm_space().lock();
        if !vm.resident_input(addr, len) { return None; }
        let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
        hint.extra = addr;
        hint.data[0] = len;
        hint.data[1] = if len >= 512 { vm.nonzero_prefix(bytes) } else { len };
    }
    Some(unsafe { core::slice::from_raw_parts(addr as *const u8, len) })
}

// A one-entry descriptor stored in the active UP trap frame. The real
// directory entry owns the inode. No call except first write or matching
// close is executed before normalizing the descriptor in enter_user_trap.
// IRQs and faults always return there, including between open and write.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn staged_tmp(fd: usize, addr: usize, len: usize, nr: usize, hint: &mut hal::trap::Repeat) -> isize {
    if fd != hint.data[12] { return -1; }
    if nr == super::SyscallId::SYSCALL_CLOSE as usize {
        // No observers, fanotify groups, locks or other owners could
        // have been acquired. Spare shell and fd slot remain vacant.
        hint.kind = 0;
        return 0;
    }
    if nr != super::SyscallId::SYSCALL_WRITE as usize || hint.data[15] != 0
        || !OpenFlags::from_bits_truncate(hint.data[11] as i32).writable() {
        return -1;
    }
    let Some(task) = current_task() else { return -1; };
    let Some(bytes) = tmp_input(task, hint, addr, len) else { return -1; };
    // SAFETY: the just-published child has the sole inode Arc, and its
    // exact parent is pinned in RESIDENT. This vector cannot unlink it.
    let inode = unsafe { &*(hint.data[14] as *const TmpInode) };
    if !inode.try_write_resident(bytes, hint.data[1]) { return -1; }
    hint.data[15] = len;
    len as isize
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
pub(crate) fn publish_tmp(task: &TaskControlBlock, hint: &hal::trap::Repeat) {
    let flags = OpenFlags::from_bits_truncate(hint.data[11] as i32);
    let fd = task.fd_table.lock().install_tmp(flags.into(), || {
        Some(dentry::open_published(&hint.data, flags))
    });
    assert_eq!(fd, Some(hint.data[12] as isize));
}

// The caller may rewrite the name or move it within a checked page.
// Cache the verified page, never a pathname or a lookup result.
// All full traps (including IRQs and faults) revoke the page before
// another resident operation. No resident operation replaces a PTE.
#[cfg(not(feature = "smp"))]
#[inline(always)]
fn resident_name<'a>(task: &'a TaskControlBlock, hint: &mut hal::trap::Repeat,
    addr: usize) -> Option<&'a [u64; 8]>
{
    // On a hit, one unsigned bound checks the page, alignment and
    // extent. Underflow and any nonzero low bits rotate out of range.
    // A zero hint never authorizes a read, even on page zero.
    if hint.address == 0
        || addr.wrapping_sub(hint.address).rotate_right(3) > (PAGE_SIZE - 64) / 8
    {
        hint.address = name_window(task, addr)?;
    }
    // SAFETY: all 64 bytes are aligned and readable. Only a window
    // within the first page can hit the cached proof. A split window
    // always passes through name_window with interrupts still masked.
    Some(unsafe { &*(addr as *const [u64; 8]) })
}

// A range-cache miss need not be a page fault. Inspect the current
// user PTEs under the VM lock, including both pages of a split read.
// Only retain the first page base. Missing, inaccessible or unaccessed
// pages fall back without touching the pathname or changing any PTE.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn name_window(task: &TaskControlBlock, addr: usize) -> Option<usize> {
    if addr & 7 != 0 || !task.get_vm_space().lock().resident_socket_span(addr, 64, false) {
        return None;
    }
    Some(addr & !(PAGE_SIZE - 1))
}

// Only reuse existing storage. The normal entry handles an empty pool,
// a full fd table, a new directory index, quota, or a non-vacant name.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn fresh_tmp_fd(task: &TaskControlBlock) -> Option<usize> {
    if !crate::mm::allocator::heap_allocator::metadata_headroom()
        || Arc::strong_count(&task.fd_table) != 1
        || !crate::fs::tmpfs::file::TmpFile::spare_ready() { return None; }
    task.fd_table.lock().vacant_tmp_fd()
}

#[cfg(not(feature = "smp"))]
#[inline(never)]
fn resident_create(task: &TaskControlBlock, hint: &mut hal::trap::Repeat, addr: usize, flags: OpenFlags, mode: u32) -> isize {
    if !flags.contains(OpenFlags::O_CREAT)
        || flags.intersects(OpenFlags::O_DIRECTORY | OpenFlags::O_TMPFILE | OpenFlags::O_PATH)
    { return -1; }
    let Some(words) = resident_name(task, hint, addr) else { return -1; };
    // A nonzero directory proof can survive only a successful cached
    // creation. All misses, faults and IRQs return through the full trap,
    // which clears data[2] before rearming the kind-zero vector. Only
    // closing the matching staged descriptor goes directly back to
    // kind zero, without consuming the slot or the spare file shell.
    // Any installed close revokes this proof above. No other admitted
    // operation can change fd ownership, limits, vacancies or the shell.
    let fd = if hint.data[2] != 0 {
        hint.data[12]
    } else {
        let Some(fd) = fresh_tmp_fd(task) else { return -1; };
        hint.data[12] = fd;
        fd
    };
    if dentry::create_cached(words, mode, &mut hint.data, |parent| {
        let (effective, gid) = creation_attrs(task, mode, InodeMode::FILE, parent);
        (effective, task.euid() as u32, gid)
    }).is_none() { return -1; }
    hint.data[11] = flags.bits() as usize;
    hint.data[15] = 0;
    hint.kind = hal::trap::Repeat::TMP_OPEN;
    fd as isize
}

/// syscall: openat
/// If the pathname given in pathname is relative, 
/// then it is interpreted relative to the directory referred to by the file descriptor dirfd 
/// (rather than relative to the current working directory of the calling process, 
/// as is done by open(2) for a relative pathname).
/// If pathname is relative and dirfd is the special value AT_FDCWD, 
/// then pathname is interpreted relative to the current working directory of the calling process (like open(2)).
/// If pathname is absolute, then dirfd is ignored.
pub fn sys_openat(dirfd: isize, pathname: *const u8, flags: i32, mode: u32) -> SysResult {
    open_from(current_task().unwrap(), dirfd, pathname, flags, mode)
}

pub(crate) fn open_from(
    task: &Arc<TaskControlBlock>, dirfd: isize, pathname: *const u8, flags: i32, mode: u32,
) -> SysResult {
    let open_flags = OpenFlags::from_bits_truncate(flags);
    #[cfg(not(feature = "smp"))]
    let create = open_flags.contains(OpenFlags::O_CREAT)
        && !open_flags.intersects(OpenFlags::O_DIRECTORY | OpenFlags::O_TMPFILE | OpenFlags::O_PATH)
        && !fanotify::has_groups();
    #[cfg(not(feature = "smp"))]
    if create {
        if let Some((parent, leaf)) = cached_window(task, pathname, dentry::short_child)? {
            if let Some(file) = create_in_parent(task, &parent, dentry::Component::Window(&leaf),
                open_flags, mode)? {
                return install_open_file(task, file, open_flags);
            }
        }
    }
    let mut storage = PathBuffer([0; 64]);
    let path = user_path_to_stack(&mut storage,
            UserPtrRaw::new(pathname),
            &mut task.get_vm_space().lock()
    )?;
    let path_str = path.as_str();
    #[cfg(not(feature = "smp"))]
    if create {
        if let Some(file) = create_resident_file(task, path_str, open_flags, mode)? {
            return install_open_file(task, file, open_flags);
        }
    }
    open_resolved(task, dirfd, path_str, open_flags, AtFlags::from_bits_truncate(flags), mode)
}

#[inline(never)]
fn open_resolved(task: &Arc<TaskControlBlock>, dirfd: isize, path_str: &str, open_flags: OpenFlags,
    at_flags: AtFlags, mode: u32) -> SysResult
{
    let dentry = lookup_path(task, dirfd, path_str, at_flags)?;
    let mut created = false;
    if open_flags.contains(OpenFlags::O_CREAT) {
        if open_flags.contains(OpenFlags::O_EXCL) && dentry.state() != DentryState::NEGATIVE {
            return Err(SysError::EEXIST);
        }
        if dentry.state() == DentryState::NEGATIVE {
            let path_name = path_basename(path_str).ok_or(SysError::ENOENT)?;
            create_entry(&task, &dentry, path_name, mode, InodeMode::FILE)?;
            created = true;
        }
    }
    if dentry.state() == DentryState::NEGATIVE {
        log::debug!("cannot open {}, not exist", path_str);
        return Err(SysError::ENOENT);
    }
    if !created {
        let inode = dentry.inode().ok_or(SysError::ENOENT)?;
        if open_flags.writable() || (open_flags.contains(OpenFlags::O_TRUNC) || open_flags.contains(OpenFlags::O_TMPFILE)) {
            inode.check_write_mount()?;
        }
        if open_flags.contains(OpenFlags::O_DIRECTORY) && inode.inode_type() != InodeMode::DIR {
            return Err(SysError::ENOTDIR);
        }
        if open_flags.contains(OpenFlags::O_TRUNC) && inode.inode_type() == InodeMode::FILE {
            inode.truncate(0)?;
        }
    } else if open_flags.contains(OpenFlags::O_DIRECTORY) {
        return Err(SysError::ENOTDIR);
    }
    let file = dentry.open_with_flags(open_flags).ok_or(SysError::ENOENT)?;
    publish_open_file(task, file, open_flags)
}

fn publish_open_file(task: &TaskControlBlock, file: Arc<dyn File>, open_flags: OpenFlags) -> SysResult {
    let need_fanotify = !open_flags.contains(OpenFlags::O_PATH) && fanotify::has_groups();
    let fanotify_file = if need_fanotify { Some(file.clone()) } else { None };
    let fd = install_open_file(task, file, open_flags)?;
    if let Some(f) = fanotify_file {
        fanotify::emit(&f, fanotify::OPEN);
    }
    log::debug!("return fd {fd}");
    Ok(fd)
}

// Resident creation is synchronous on UP and checked that no fanotify
// groups existed before looking up the name. Other opens use the wrapper.
#[inline]
fn install_open_file(task: &TaskControlBlock, file: Arc<dyn File>, open_flags: OpenFlags) -> SysResult {
    task.with_mut_fd_table(|table| {
        table.install(FdInfo { file, flags: open_flags.into() }).map(|fd| fd as isize)
    })
}

/// syscall: mkdirat
/// If the pathname given in pathname is relative, 
/// then it is interpreted relative to the directory referred to by the file descriptor dirfd 
/// (rather than relative to the current working directory of the calling process, 
/// as is done by mkdir(2) for a relative pathname).
/// If pathname is relative and dirfd is the special value AT_FDCWD, 
/// then pathname is interpreted relative to the current working directory of the calling process (like mkdir(2)).
/// If pathname is absolute, then dirfd is ignored.
pub fn sys_mkdirat(dirfd: isize, pathname: *const u8, mode: usize) -> SysResult {
    let task = current_task().unwrap();
    let mut storage = PathBuffer([0; 64]);
    let path = user_path_to_stack(&mut storage, UserPtrRaw::new(pathname), &mut task.get_vm_space().lock())?;
    let dentry = lookup_path(task, dirfd, &path, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    if !dentry.is_negative() {
        return Err(SysError::EEXIST);
    }
    let name = path_basename(&path).ok_or(SysError::EINVAL)?;
    create_entry(task, &dentry, name, mode as u32, InodeMode::DIR)
}

pub fn sys_mknodat(dirfd: isize, pathname: *const u8, mode: u32) -> SysResult {
    let task = current_task().unwrap();
    let kind = InodeMode::from_bits_truncate(mode) & InodeMode::TYPE_MASK;
    let kind = if kind.is_empty() { InodeMode::FILE } else { kind };
    if !matches!(kind, InodeMode::FILE | InodeMode::FIFO | InodeMode::SOCKET) {
        return Err(if matches!(kind, InodeMode::BLOCK | InodeMode::CHAR) { SysError::EPERM } else { SysError::EINVAL });
    }
    // Creating a special inode requires a backend that implements its data path.
    if kind != InodeMode::FILE {
        return Err(SysError::EOPNOTSUPP);
    }
    let _topology = MOUNT_TOPOLOGY.lock();
    let path = user_path_to_string(UserPtrRaw::new(pathname), &mut task.get_vm_space().lock())?;
    let dentry = at_helper(task.clone(), dirfd, pathname, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    if !dentry.is_negative() {
        return Err(SysError::EEXIST);
    }
    let name = abs_path_to_name(&path).ok_or(SysError::EINVAL)?;
    create_entry(&task, &dentry, &name, mode, kind)
}

fn create_entry(
    task: &TaskControlBlock, dentry: &Arc<dyn Dentry>, name: &str, mode: u32, kind: InodeMode,
) -> SysResult {
    if !dentry.name_eq(name) {
        return Err(SysError::ENOENT);
    }
    let parent = dentry.parent().ok_or(SysError::ENOENT)?;
    let parent_inode = parent.inode().ok_or(SysError::ENOENT)?;
    let (mode, gid) = creation_attrs(task, mode, kind, parent_inode.as_ref());
    if parent.children_resident() {
        if !crate::mm::allocator::heap_allocator::metadata_headroom() {
            return Err(SysError::ENOMEM);
        }
        parent.reserve_child()?;
    }
    let inode = parent_inode.create(name, mode)?;
    inode.inode_inner().set_mode(mode);
    inode.inode_inner().set_uid(task.euid() as u32);
    inode.inode_inner().set_gid(gid);
    let watched = fanotify::has_groups().then(|| inode.clone());
    dentry.set_inode(inode);
    parent.add_child(dentry.clone());
    if let Some(inode) = watched {
        fanotify::entry(dentry, &inode, fanotify::CREATE);
    }
    Ok(0)
}

// Plain names under a fully resident tmpfs directory. The prefix hint
// accepts only stable directory edges. Root may search every directory,
// other credentials must use the component-by-component permission walk.
// Resolve the final name again even when the caller reused its path buffer.
#[cfg(not(feature = "smp"))]
#[inline]
fn resident_stat_inode(task: &TaskControlBlock, path: &str) -> Option<Arc<dyn Inode>> {
    if !path.starts_with('/') || path.len() >= 64 || task.euid() != 0 { return None; }
    let (prefix, name) = split_parent(path)?;
    if prefix.is_empty() || matches!(name, "" | "." | "..") { return None; }
    let parent = dentry::resident_parent(prefix)?;
    let child = parent.get_child(name)?.mounted_view();
    if child.is_negative() { return None; }
    let inode = child.inode()?;
    if inode.as_tmp().is_none() || inode.inode_type() != InodeMode::FILE { return None; }
    Some(inode)
}

/// syscall: fstatat
pub fn sys_fstatat(dirfd: isize, pathname: *const u8, stat_buf: usize, flags: i32) -> SysResult {
    let _sum_guard= SumGuard::new();
    let at_flags = AtFlags::from_bits_truncate(flags);
    let task = current_task().unwrap();
    if pathname.is_null() && !at_flags.contains(AtFlags::AT_EMPTY_PATH) {
        return Err(SysError::EFAULT);
    }
    // fstat wrappers pass a one-byte empty name. Keep normal resolution
    // for real names and AT_FDCWD, and preserve the error on a bad pointer.
    #[cfg(not(feature = "smp"))]
    if dirfd >= 0 && flags == AtFlags::AT_EMPTY_PATH.bits() && !pathname.is_null() {
        let byte = UserPtrRaw::new(pathname)
            .ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
        if *byte.to_ref() == 0 {
            return stat_descriptor(task, dirfd as usize, Some(pathname as usize), stat_buf);
        }
    }
    let mut storage = PathBuffer([0; 64]);
    let path = if pathname.is_null() {
        StackPath::Inline("")
    } else {
        user_path_to_stack(&mut storage, UserPtrRaw::new(pathname), &mut task.get_vm_space().lock())?
    };
    #[cfg(not(feature = "smp"))]
    if let Some(inode) = resident_stat_inode(task, path.as_str()) {
        return write_stat(task, stat_buf, &inode.getattr());
    }
    let stat = if path.as_str().is_empty() && at_flags.contains(AtFlags::AT_EMPTY_PATH) {
        if dirfd as i32 != AtFlags::AT_FDCWD.bits() {
            // libc can implement fstat via newfstatat(fd, "", AT_EMPTY_PATH).
            // Share the synchronous descriptor borrow and unaligned store.
            return stat_generic(task, dirfd as usize, stat_buf);
        }
        task.cwd().inode().ok_or(SysError::ENOENT)?.getattr()
    } else {
        lookup_path(task, dirfd, path.as_str(), at_flags)?.inode().ok_or(SysError::ENOENT)?.getattr()
    };
    write_stat(task, stat_buf, &stat)
}

/// chdir() changes the current working directory of the calling
/// process to the directory specified in path.
/// On success, zero is returned.  On error, -1 is returned, and errno
/// is set to indicate the error.
pub fn sys_chdir(path: *const u8) -> SysResult {
    let task = current_task().unwrap().clone();
    let path = user_path_to_string(
            UserPtrRaw::new(path), 
            &mut task.get_vm_space().lock()
        )?;
    let identity = (task.euid(), task.egid());
    let new_dentry = resolve_search_path(&task, AtFlags::AT_FDCWD.bits() as isize, &path, false, identity)?;
    let inode = new_dentry.inode().ok_or(SysError::ENOENT)?;
    if inode.inode_type() != InodeMode::DIR {
        return Err(SysError::ENOTDIR);
    }
    check_mode(inode.as_ref(), identity, X_OK)?;
    task.set_cwd(new_dentry);
    Ok(0)
}

/// The fchdir() function shall be equivalent to chdir() except that
/// the directory that is to be the new current working directory is
/// specified by the file descriptor fildes.
pub fn sys_fchdir(fd: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let dir = task.with_fd_table(|t| t.get_file(fd))?;
    let dentry = dir.dentry().unwrap();
    let inode = dentry.inode().unwrap();
    if !inode.inode_type().is_dir() {
        return Err(SysError::ENOTDIR);
    }
    log::debug!("[fchdir]: task {} change cwd to {}", task.tid(), dentry.path());
    task.set_cwd(dentry);
    Ok(0)
}


pub const PIPE_BUF_LEN: usize = 16 * PAGE_SIZE;
/// pipe() creates a pipe, a unidirectional data channel 
/// that can be used for interprocess communication. 
/// The array pipefd is used to return two file descriptors 
/// referring to the ends of the pipe. 
/// pipefd[0] refers to the read end of the pipe. 
/// pipefd[1] refers to the write end of the pipe. 
/// Data written to the write end of the pipe is buffered by the kernel 
/// until it is read from the read end of the pipe.
/// Nonblocking belongs to the shared open descriptions. CLOEXEC stays
/// on the descriptor table entries, independent of dup aliases.
pub fn sys_pipe2(pipe: *mut i32, flags: u32) -> SysResult {
    let task = current_task().unwrap().clone();
    let open_flags = OpenFlags::from_bits_truncate(flags as i32);
    let pipefd = UserSliceRaw::new(pipe, 2)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let (read_file, write_file) = make_pipe(PIPE_BUF_LEN);
    let status = open_flags & OpenFlags::O_NONBLOCK;
    read_file.set_flags(status);
    write_file.set_flags(status | OpenFlags::O_WRONLY);
    let (read_fd, write_fd) = task.with_mut_fd_table(|table| {
        let read_fd = table.alloc_fd()?;
        table.put_file(read_fd, FdInfo { file: read_file, flags: open_flags.into() })?;
        let write_fd = table.alloc_fd().and_then(|fd| {
            table.put_file(fd, FdInfo { file: write_file, flags: open_flags.into() })?;
            Ok(fd)
        });
        match write_fd {
            Ok(fd) => Ok((read_fd, fd)),
            Err(err) => {
                table.remove(read_fd)?;
                Err(err)
            }
        }
    })?;

    log::debug!("read fd: {}, write fd: {}", read_fd, write_fd);
    pipefd.to_mut()[0] = read_fd as i32;
    pipefd.to_mut()[1] = write_fd as i32;
    Ok(0)
}

/// syscall fstat
pub fn sys_fstat(fd: usize, stat_buf: usize) -> SysResult {
    fstat_from(current_task().unwrap(), fd, stat_buf)
}

#[cfg(not(feature = "smp"))]
fn stat_descriptor(task: &TaskControlBlock, fd: usize, name: Option<usize>, buf: usize) -> SysResult {
    let table = task.fd_table.lock();
    let file = table.get_file_ref(fd)?;
    let Some(inode) = file.borrowed_stat_inode() else {
        let owned = file.clone();
        drop(table);
        return stat_owned(task, owned, buf);
    };
    let fields = inode.getattr();
    let tmp = inode.as_tmp().is_some();
    drop(table);
    write_stat(task, buf, &fields)?;
    // Only a regular tmpfs object is quiescent for the entire UP slice.
    // The short path rereads the name and rewrites all 128 output bytes.
    // Synthetic attributes and device-backed metadata are always queried.
    if buf & 7 == 0 && tmp && name.is_none_or(|p| p.wrapping_sub(buf) >= 128)
        && fields.st_mode & 0o170000 == 0o100000
    {
        let vm = task.get_vm_space().lock();
        let path = name.map_or(Some(0), |p| vm.repeat_word(p, 1, false));
        if let (Some(address), Some(extra)) = (vm.repeat_word(buf, 128, true), path)
        {
            let hint = &mut task.get_trap_cx().repeat;
            hint.fd_or_signo = fd;
            hint.address = address;
            hint.extra = extra;
            // Kstat uses explicit zero-filled padding for both LP64 ABIs.
            let words: [usize; 15] = unsafe { core::mem::transmute(fields) };
            hint.data[..15].copy_from_slice(&words);
            hint.data[15] = 0;
            hint.kind = if name.is_some() {
                hal::trap::Repeat::ATTR
            } else {
                hal::trap::Repeat::DIRECT_ATTR
            };
        }
    }
    Ok(0)
}

pub(crate) fn fstat_from(task: &TaskControlBlock, fd: usize, stat_buf: usize) -> SysResult {
    #[cfg(not(feature = "smp"))]
    {
        let _sum_guard = SumGuard::new();
        stat_descriptor(task, fd, None, stat_buf)
    }
    #[cfg(feature = "smp")]
    stat_generic(task, fd, stat_buf)
}

fn stat_generic(task: &TaskControlBlock, fd: usize, stat_buf: usize) -> SysResult {
    let _sum_guard = SumGuard::new();
    // Keep the snapshot in the inode callback's return slot. Passing a
    // full Kstat through Result<ControlFlow<...>> copied the record twice.
    // Only the description, never the descriptor lock, can outlive lookup.
    let table = task.fd_table.lock();
    let file = table.get_file_ref(fd)?;
    if let Some(inode) = file.borrowed_stat_inode() {
        let fields = inode.getattr();
        drop(table);
        return write_stat(task, stat_buf, &fields);
    }
    // A synthetic inode (notably /proc/self/fdinfo) can reenter this table.
    let file = file.clone();
    drop(table);
    stat_owned(task, file, stat_buf)
}

#[inline(never)]
fn stat_owned(task: &TaskControlBlock, file: Arc<dyn File>, stat_buf: usize) -> SysResult {
    // Borrow the payload in the filesystem's result slot. Extracting
    // a by-value Kstat here forced another 120-byte temporary on RV64.
    match file.stat() {
        Ok(ref stat) => write_stat(task, stat_buf, stat),
        Err(error) => Err(error),
    }
}

#[inline]
fn write_stat(task: &TaskControlBlock, stat_buf: usize, stat: &Kstat) -> SysResult {
    // Both LP64 ABIs end struct stat with two unused u32 fields.
    // Validate the entire record before writing any field, including on
    // the unaligned path where a trailing word can straddle a guard page.
    #[repr(C)]
    struct UserStat {
        fields: Kstat,
        unused: [u32; 2],
    }
    const _: () = assert!(size_of::<UserStat>() == 128);
    let ptr = UserPtrRaw::new(stat_buf as *const UserStat)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    if stat_buf % align_of::<UserStat>() == 0 {
        let out = ptr.to_mut();
        out.fields = *stat;
        out.unused = [0; 2];
    } else {
        unsafe { write_unaligned_stat(stat_buf as *mut UserStat, UserStat { fields: *stat, unused: [0; 2] }); }
    }
    Ok(0)
}

// Keep the bytewise RV64 fallback separate from aligned whole-word stores.
#[cold]
#[inline(never)]
unsafe fn write_unaligned_stat<T>(dst: *mut T, value: T) {
    unsafe { dst.write_unaligned(value); }
}

/// Return the filesystem for a resolved path, including paths relative to cwd.
pub fn sys_statfs(path: usize, buf_ptr: usize) -> SysResult {
    let task = current_task().unwrap();
    let dentry = at_helper(task.clone(), AtFlags::AT_FDCWD.bits() as isize, path as *const u8, AtFlags::empty())?;
    if dentry.is_negative() {
        return Err(SysError::ENOENT);
    }
    write_statfs(&task, dentry.inode().ok_or(SysError::ENOENT)?, buf_ptr)
}

pub fn sys_fstatfs(fd: usize, buf_ptr: usize) -> SysResult {
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_file(fd))?;
    write_statfs(&task, file.inode()?, buf_ptr)
}

fn write_statfs(task: &TaskControlBlock, inode: Arc<dyn crate::fs::vfs::Inode>, buf: usize) -> SysResult {
    let sb = inode.inode_inner().super_block.as_ref()
        .and_then(|sb| sb.upgrade()).ok_or(SysError::ENODEV)?;
    let fs = sb.inner().fs_type.upgrade().ok_or(SysError::ENODEV)?;
    let magic = match fs.name() {
        "tmpfs" => 0x0102_1994,
        "ext2" | "ext3" | "ext4" | "sdcard" => 0xef53,
        "proc" | "procfs" => 0x9fa0,
        "devfs" => 0x0102_1994,
        "fat32" | "vfat" => 0x4d44,
        _ => return Err(SysError::ENODEV),
    };
    let buf = UserPtrRaw::new(buf as *mut StatFs)
        .ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
    let (block_size, blocks, free, files, free_files) = if let Some(usage) = sb.block_usage()? {
        (usage.block_size as usize, usage.blocks, usage.free, 0, 0)
    } else {
        let (blocks, free) = sb.inner().page_quota.as_ref()
            .map(|quota| quota.counts()).unwrap_or((1 << 27, 1 << 26));
        (PAGE_SIZE, blocks as u64, free as u64, 1 << 10, 1 << 9)
    };
    buf.write(StatFs {
        f_type: magic,
        f_bsize: block_size as i64,
        f_blocks: blocks as _,
        f_bfree: free as _,
        f_bavail: free as _,
        f_files: files,
        f_ffree: free_files,
        f_fsid: sb.inner().filesystem_id(),
        f_namelen: 255,
        f_frsize: block_size as isize,
        f_flags: (sb.inner().mount_flags() & MountFlags::MS_RDONLY).bits() as _,
        f_spare: [0; 4],
    });
    Ok(0)
}

// AT_EMPTY_PATH refers to the open description. Its directory entry
// may have been detached or replaced since open (including by rename).
#[inline]
fn descriptor_inode(task: &TaskControlBlock, dirfd: isize) -> Result<Arc<dyn Inode>, SysError> {
    if dirfd as i32 == AtFlags::AT_FDCWD.bits() {
        return task.cwd().inode().ok_or(SysError::ENOENT);
    }
    let file = task.with_fd_table(|table| table.get_file(dirfd as usize))?;
    file.inode()
}

/// syscall statx
pub fn sys_statx(dirfd: isize, pathname: *const u8, flags: i32, mask: u32, statx_buf: VirtAddr) -> SysResult {
    let _sum_guard = SumGuard::new();
    const STATX_RESERVED: u32 = 0x8000_0000;
    let supported = AtFlags::AT_SYMLINK_NOFOLLOW | AtFlags::AT_NO_AUTOMOUNT
        | AtFlags::AT_EMPTY_PATH | AtFlags::AT_STATX_SYNC_TYPE;
    let at_flags = AtFlags::from_bits_truncate(flags);
    if flags & !supported.bits() != 0 || at_flags.contains(AtFlags::AT_STATX_SYNC_TYPE)
        || mask & STATX_RESERVED != 0
    {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    let mut storage = PathBuffer([0; 64]);
    let path = if pathname.is_null() {
        if !at_flags.contains(AtFlags::AT_EMPTY_PATH) { return Err(SysError::EFAULT); }
        StackPath::Inline("")
    } else {
        user_path_to_stack(&mut storage, UserPtrRaw::new(pathname), &mut task.get_vm_space().lock())?
    };
    #[cfg(not(feature = "smp"))]
    let resident = resident_stat_inode(task, path.as_str());
    #[cfg(feature = "smp")]
    let resident: Option<Arc<dyn Inode>> = None;
    let inode = if let Some(inode) = resident {
        inode
    } else if path.as_str().is_empty() && at_flags.contains(AtFlags::AT_EMPTY_PATH) {
        descriptor_inode(task, dirfd)?
    } else {
        resolve_search_path(task, dirfd, path.as_str(), at_flags.contains(AtFlags::AT_SYMLINK_NOFOLLOW),
            (task.euid(), task.egid()))?.inode().ok_or(SysError::ENOENT)?
    };
    let statx = inode.getxattr(XstatMask::from_bits_truncate(mask));
    // Marshal the LP64 ABI explicitly. Xstat has implicit padding and
    // only the defined fields. The output includes the reserved tail.
    let words = statx_words(&statx);
    let buf = statx_buf.0;
    let mut vm = task.get_vm_space().lock();
    let dst = UserPtrRaw::new(buf as *mut [u64; 32])
        .ensure_write(&mut vm).ok_or(SysError::EFAULT)?;
    if buf & 7 != 0 {
        unsafe { write_unaligned_stat(buf as *mut [u64; 32], words); }
        return Ok(0);
    }
    dst.write(words);
    #[cfg(not(feature = "smp"))]
    if dirfd >= 0 && flags & !AtFlags::AT_NO_AUTOMOUNT.bits() == AtFlags::AT_EMPTY_PATH.bits()
        && !pathname.is_null() && (pathname as usize).wrapping_sub(buf) >= 256
        && path.as_str().is_empty() && inode.as_tmp().is_some()
        && statx.stx_mode & 0o170000 == 0o100000 && words[16..].iter().all(|x| *x == 0)
    {
        if let (Some(address), Some(extra)) = (vm.repeat_word(buf, 256, true),
            vm.repeat_word(pathname as usize, 1, false))
        {
            let hint = &mut task.get_trap_cx().repeat;
            hint.fd_or_signo = dirfd as usize;
            hint.address = address;
            hint.extra = extra;
            for (d, w) in hint.data.iter_mut().zip(words.iter()) { *d = *w as usize; }
            hint.kind = hal::trap::Repeat::EXTENDED_ATTR;
        }
    }
    Ok(0)
}

// Both targets use the little-endian 256-byte Linux statx record.
fn statx_words(x: &Xstat) -> [u64; 32] {
    let pair = |lo: u32, hi: u32| lo as u64 | ((hi as u64) << 32);
    [
        pair(x.stx_mask, x.stx_blksize), x.stx_attributes,
        pair(x.stx_nlink, x.stx_uid), pair(x.stx_gid, x.stx_mode as u32),
        x.stx_ino, x.stx_size, x.stx_blocks, x.stx_attributes_mask,
        x.stx_atime.tv_sec as u64, x.stx_atime.tv_nsec as u64,
        x.stx_btime.tv_sec as u64, x.stx_btime.tv_nsec as u64,
        x.stx_ctime.tv_sec as u64, x.stx_ctime.tv_nsec as u64,
        x.stx_mtime.tv_sec as u64, x.stx_mtime.tv_nsec as u64,
        pair(x.stx_rdev_major, x.stx_rdev_minor), pair(x.stx_dev_major, x.stx_dev_minor),
        x.stx_mnt_id, pair(x.stx_dio_mem_align, x.std_dio_offset_align),
        x.stx_subvol, pair(x.stx_atomic_write_unit_min, x.stx_atomic_write_unit_max),
        pair(x.stx_atomic_write_segments_max, x.stx_dio_read_offset_align),
        0, 0, 0, 0, 0, 0, 0, 0, 0,
    ]
}

/// syscall: syslog
/// TODO: unimplement
pub fn sys_syslog(_log_type: usize, _bufp: usize, _len: usize) -> SysResult {
    Ok(0)
}



/// Write Linux dirent64 records, with an opaque cursor for the next entry.
pub fn sys_getdents64(fd: usize, buf: usize, len: usize) -> SysResult {
    const NAME_OFFSET: usize = 19;
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_file(fd))?;
    let directory = file.dentry().ok_or(SysError::ENOTDIR)?;
    if !directory.inode().ok_or(SysError::ENOENT)?.inode_type().is_dir() {
        return Err(SysError::ENOTDIR);
    }
    let children = directory.load_child_dentry()?;
    let user_buf = UserSliceRaw::new(buf as *mut u8, len)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let output = user_buf.to_mut();
    let mut written = 0;
    for (index, child) in children.iter().enumerate().skip(file.pos()) {
        let entry_name = child.name();
        let name = entry_name.as_bytes();
        let size = (NAME_OFFSET + name.len() + 1 + 7) & !7;
        if size > output.len() - written {
            if written == 0 {
                return Err(SysError::EINVAL);
            }
            break;
        }
        let inode = child.inode().ok_or(SysError::ENOENT)?;
        let record = &mut output[written..written + size];
        record.fill(0);
        record[..8].copy_from_slice(&(inode.inode_inner().ino as u64).to_ne_bytes());
        record[8..16].copy_from_slice(&((index + 1) as i64).to_ne_bytes());
        record[16..18].copy_from_slice(&(size as u16).to_ne_bytes());
        record[18] = DirentFileType::from_inode_mode(inode.inode_inner().mode()).bits();
        record[NAME_OFFSET..NAME_OFFSET + name.len()].copy_from_slice(name);
        written += size;
        file.set_pos(index + 1);
    }
    Ok(written as isize)
}

/// unlink() deletes a name from the filesystem.  If that name was the
/// last link to a file and no processes have the file open, the file
/// is deleted and the space it was using is made available for reuse.
/// If the name was the last link to a file but any processes still
/// have the file open, the file will remain in existence until the
/// last file descriptor referring to it is closed.
/// If the name referred to a symbolic link, the link is removed.
/// If the name referred to a socket, FIFO, or device, the name for it
/// is removed but processes which have the object open may continue to use it.
/// (todo): now only remove, but not check for remaining referred.
pub fn sys_unlinkat(dirfd: isize, pathname: *const u8, flags: i32) -> SysResult {
    unlink_from(current_task().unwrap(), dirfd, pathname, flags)
}

/// Keep the short, resident lookup separate from the arbitrary-length
/// fallback. The synchronous trap already has a stable task reference.
#[inline(always)]
pub(crate) fn unlink_from(
    task: &Arc<TaskControlBlock>, dirfd: isize, pathname: *const u8, flags: i32,
) -> SysResult {
    const AT_REMOVEDIR: i32 = 0x200;
    if flags & !AT_REMOVEDIR != 0 {
        return Err(SysError::EINVAL);
    }
    #[cfg(not(feature = "smp"))]
    if flags == 0 && !fanotify::has_groups() {
        if unlink_snapshot(task, pathname)? { return Ok(0); }
    }
    unlink_path(task, dirfd, pathname, flags)
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn unlink_snapshot(task: &TaskControlBlock, pathname: *const u8) -> Result<bool, SysError> {
    match cached_window(task, pathname, |words| {
        let _topology = MOUNT_TOPOLOGY.lock();
        dentry::unlink_short(words)
    })? {
        None => Ok(false),
        Some(result) => result.map(|_| true),
    }
}

#[inline(never)]
fn unlink_path(
    task: &Arc<TaskControlBlock>, dirfd: isize, pathname: *const u8, flags: i32,
) -> SysResult {
    let mut storage = PathBuffer([0; 64]);
    let path = user_path_to_stack(&mut storage,
            UserPtrRaw::new(pathname), 
            &mut task.get_vm_space().lock()
        )?;
    let path_str = path.as_str();
    if path_str == "." {
        return Err(SysError::EINVAL)
    }
    let _topology = MOUNT_TOPOLOGY.lock();
    #[cfg(not(feature = "smp"))]
    if flags == 0 && !fanotify::has_groups() {
        if let Some(result) = dentry::unlink_resident(path_str) {
            return result;
        }
    }
    unlink_resolved(task, dirfd, path_str, flags)
}

// The caller keeps the mount topology stable across both paths.
#[inline(never)]
fn unlink_resolved(task: &Arc<TaskControlBlock>, dirfd: isize, path_str: &str, flags: i32) -> SysResult {
    const AT_REMOVEDIR: i32 = 0x200;
    log::debug!("[sys_unlinkat]: task {} unlink {}", task.tid(), path_str);
    let dentry = lookup_path(task, dirfd, path_str, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    if dentry.is_mount_root() {
        return Err(SysError::EBUSY);
    }
    if dentry.is_negative() {
        return Err(SysError::ENOENT);
    }
    // Read the resolved name and parent under one lock, including aliases.
    let (key, parent) = dentry.location_key();
    let name = key.as_ref();
    let Some(parent) = parent else {
        warn!("cannot unlink root!");
        return Err(SysError::ENOENT);
    };
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    inode.check_write_mount()?;
    inode.is_unlinkable()?;
    let inode_mode = inode.inode_inner().mode();
    let is_dir = inode_mode.get_type() == InodeMode::DIR;
    if flags == AT_REMOVEDIR && !is_dir {
        return Err(SysError::ENOTDIR);
    } else if flags != AT_REMOVEDIR && is_dir {
        return Err(SysError::EISDIR);
    }

    // further error check
    if is_dir {
        if Arc::ptr_eq(&dentry, &task.cwd()) {
            return Err(SysError::EINVAL)
        }
        if dentry.has_active_children() {
            return Err(SysError::ENOTEMPTY)
        }
    }

    let is_tmpfs = inode.downcast_ref::<TmpInode>().is_some();
    if !is_tmpfs {
        let directory = parent.inode().ok_or(SysError::ENOENT)?;
        directory.remove(name, inode_mode)
            .map_err(|e| SysError::from_repr(e.abs()).unwrap_or(SysError::EIO))?;
        inode.on_unlinked();
    }
    if is_dir {
        dentry::invalidate_parent();
    }
    dentry.clear_inode();
    parent.remove_child(name);
    fanotify::entry(&dentry, &inode, fanotify::DELETE);
    notify_unlink(&dentry, &inode);
    if !is_tmpfs {
        dentry::global_uncache_dentry(&dentry);
    }

    Ok(0)
}

fn notify_unlink(dentry: &Arc<dyn Dentry>, inode: &Arc<dyn Inode>) {
    if inode.downcast_ref::<TmpInode>().is_none()
        && !inode.downcast_ref::<Ext4Inode>().is_some_and(|ext| ext.persistent_id().is_some())
    {
        return;
    }
    let inner = inode.inode_inner();
    let links = inner.nlink().saturating_sub(1);
    inner.set_nlink(links);
    if links == 0 || inode.inode_type().is_dir() {
        fanotify::entry(dentry, inode, fanotify::DELETE_SELF);
    }
}

/// syscall: symlinkat
pub fn sys_symlinkat(old_path_ptr: *const u8, new_dirfd: isize, new_path_ptr: *const u8) -> SysResult {
    let task = current_task().unwrap().clone();
    let old_path = user_path_to_string(
        UserPtrRaw::new(old_path_ptr), 
        &mut task.get_vm_space().lock())?;
    let new_path = user_path_to_string(
        UserPtrRaw::new(new_path_ptr), 
        &mut task.get_vm_space().lock())?;
    if old_path.is_empty() || new_path.is_empty() {
        return Err(SysError::ENOENT);
    }
    log::info!("[sys_symlinkat] task {}, sym-link old path {} to new path {}, fd {new_dirfd}", task.tid(), old_path, new_path);
    let (parent_path, name) = match new_path.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some(parts) => parts,
        None => (".", new_path.as_str()),
    };
    if name.is_empty() || name == "." || name == ".." {
        let existing = at_helper1(task, new_dirfd, &new_path, AtFlags::AT_SYMLINK_NOFOLLOW)?;
        return Err(if existing.is_negative() { SysError::ENOENT } else { SysError::EEXIST });
    }
    let parent = at_helper1(task, new_dirfd, parent_path, AtFlags::empty())?;
    let directory = parent.inode().ok_or(SysError::ENOENT)?;
    if directory.inode_type() != InodeMode::DIR {
        return Err(SysError::ENOTDIR);
    }
    let link = parent.clone().walk(name)?;
    if !link.is_negative() {
        return Err(SysError::EEXIST);
    }
    let inode = directory.symlink(&old_path, &link.path())?;
    link.set_inode(inode);
    parent.add_child(link);
    Ok(0)
}

fn chmod_inode(inode: &dyn crate::fs::vfs::Inode, uid: i32, mode: u32) -> SysResult {
    inode.check_write_mount()?;
    let metadata = inode.inode_inner();
    if uid != 0 && uid as u32 != metadata.uid() {
        return Err(SysError::EPERM);
    }
    let permissions = InodeMode::from_bits_truncate(mode & 0o7777);
    metadata.set_mode(inode.inode_type() | permissions);
    Ok(0)
}

/// Modify the permissions of a file relative to a directory descriptor.
pub fn sys_fchmodat(dirfd: isize, pathname: *const u8, mode: u32, flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let uid = task.euid();
    let dentry = at_helper(task, dirfd, pathname, AtFlags::from_bits_truncate(flags))?;
    if dentry.is_negative() {
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    chmod_inode(inode.as_ref(), uid, mode)?;
    fanotify::entry(&dentry, &inode, fanotify::ATTRIB);
    Ok(0)
}

/// Modify the permissions of an open file.
pub fn sys_fchmod(fd: isize, mode: u32) -> SysResult {
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_file(fd as usize))?;
    let inode = file.inode()?;
    chmod_inode(inode.as_ref(), task.euid(), mode)?;
    fanotify::emit(&file, fanotify::ATTRIB);
    Ok(0)
}

/// change the owner and group of a file
pub fn sys_fchownat(dirfd: isize, pathname: *const u8, uid: i32, gid: i32, flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let at_flags = AtFlags::from_bits_truncate(flags);
    log::info!("[fchownat] at_flags {:?} flags {:#x}", at_flags, flags);
    if flags != 0 && !at_flags
    .intersection(!(AtFlags::AT_EMPTY_PATH | AtFlags::AT_SYMLINK_NOFOLLOW)).is_empty() {
        return Err(SysError::EINVAL);
    }
    let path = user_path_to_string(
        UserPtrRaw::new(pathname), 
        &mut task.get_vm_space().lock())?;
    log::info!("[sys_fchownat] path {} owner {}, gid {}", path, uid, gid);
    let dentry = at_helper(task, dirfd, pathname, at_flags)?;
    if dentry.is_negative() && dentry.inode().is_none() {
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    inode.check_write_mount()?;
    if gid != -1 {
        inode.inode_inner().set_gid(gid as u32);
    }
    if uid != -1 {
        inode.inode_inner().set_uid(uid as u32);
    }
    let old_mode = inode.inode_inner().mode();
    let inode_type = old_mode.get_type();
    let new_mode = if !old_mode.contains(InodeMode::GROUP_EXEC) {
        old_mode.intersection(!InodeMode::SET_UID)
    } else {
        old_mode.intersection(!(InodeMode::SET_GID | InodeMode::SET_UID))
    };
    inode.inode_inner().set_mode(new_mode | inode_type);
    fanotify::entry(&dentry, &inode, fanotify::ATTRIB);
    Ok(0)
}


pub fn sys_fchown(fd: isize, uid: i32, gid: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_file(fd as usize))?;
    let inode = file.inode()?;
    inode.check_write_mount()?;
    if gid != -1 {
        inode.inode_inner().set_gid(gid as u32);
    }
    if uid != -1 {
        inode.inode_inner().set_uid(uid as u32);
    }
    let old_mode = inode.inode_inner().mode();
    let inode_type = old_mode.get_type();
    let new_mode = if !old_mode.contains(InodeMode::GROUP_EXEC) {
        old_mode.intersection(!InodeMode::SET_UID)
    } else {
        old_mode.intersection(!(InodeMode::SET_GID | InodeMode::SET_UID))
    };
    inode.inode_inner().set_mode(new_mode | inode_type);
    fanotify::emit(&file, fanotify::ATTRIB);
    Ok(0)
}

/// syscall: readlinkat
/// does not append
/// a terminating null byte to buf.  It will (silently) truncate the
/// contents (to a length of bufsiz characters), in case the buffer is
/// too small to hold all of the contents.
pub fn sys_readlinkat(dirfd: isize, pathname: *const u8, buf: usize, len: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let dentry = at_helper(task.clone(), dirfd, pathname, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    log::debug!("[sys_readlinkat]: reading link {}", dentry.path());
    if dentry.state() == DentryState::NEGATIVE {
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    if inode.inode_type() != InodeMode::LINK || len as i32 <= 0 {
        return Err(SysError::EINVAL);
    }
    let path = inode.readlink()?;
    // readlinkat returns the copied byte count, without a terminating NUL.
    // Neither probe nor clear the unused part of the caller's buffer.
    let count = cmp::min(len as u32 as usize, path.len());
    if count == 0 { return Ok(0); }
    let target = UserSliceRaw::new(buf as *mut u8, count)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    target.to_mut().copy_from_slice(&path.as_bytes()[..count]);
    Ok(count as isize)
}

/// syscall: utimensat
/// The utime() system call changes the access and modification times
/// of the inode specified by filename to the actime and modtime
/// fields of times respectively.  The status change time (ctime) will
/// be set to the current time, even if the other time stamps don't
/// actually change.
pub fn sys_utimensat(dirfd: isize, pathname: *const u8, times: usize, flags: i32) -> SysResult {
    const UTIME_NOW: usize = 0x3fffffff;
    const UTIME_OMIT: usize = 0x3ffffffe;
    let task = current_task().unwrap().clone();
    let at_flags = AtFlags::from_bits_truncate(flags);
    log::debug!("[sys_utimensat]: dirfd {}, pathname ptr {:#x}, flags {:?}", dirfd, pathname as usize, at_flags);
    if dirfd as i32 != AtFlags::AT_FDCWD.bits() && pathname.is_null() && at_flags.contains(AtFlags::AT_SYMLINK_NOFOLLOW) {
        return Err(SysError::EINVAL)
    }
    // VERSIONS: .... To support this, the Linux
    // utimensat() system call implements a nonstandard feature: if
    // pathname is NULL, then the call modifies the timestamps of the
    // file referred to by the file descriptor dirfd
    let inode = if pathname.is_null() {
        let file = task.with_fd_table(|t| t.get_file(dirfd as usize))?;
        file.inode().unwrap()
    } else {
        let dentry = at_helper(task.clone(), dirfd, pathname, at_flags)?;
        log::debug!("[sys_utimensat]: path: {}", dentry.path());
        if dentry.is_negative() {
            return Err(SysError::ENOENT);
        }
        dentry.inode().unwrap()
    };
    
    let inner = inode.inode_inner();
    
    let current_time = TimeSpec::from(unsafe {
        crate::timer::clock::CLOCK_DEVIATION[crate::timer::clock::CLOCK_REALTIME]
    } + get_current_time_duration());
    if times == 0 {
        inode.check_write_mount()?;
        inner.set_atime(current_time);
        inner.set_ctime(current_time);
        inner.set_mtime(current_time);
    } else {
        let times_ptr =
            UserSliceRaw::new(times as *mut TimeSpec, 2)
            .ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        let times = times_ptr.to_ref();
        if times.iter().any(|ts| ts.tv_nsec >= 1_000_000_000 && !matches!(ts.tv_nsec, UTIME_NOW | UTIME_OMIT)) {
            return Err(SysError::EINVAL);
        }
        if times.iter().all(|ts| ts.tv_nsec == UTIME_OMIT) {
            return Ok(0);
        }
        inode.check_write_mount()?;
        match times[0].tv_nsec {
            UTIME_NOW => inner.set_atime(current_time),
            UTIME_OMIT => {}
            _ => inner.set_atime(times[0]),
        }
        match times[1].tv_nsec {
            UTIME_NOW => *inner.mtime.lock() = current_time,
            UTIME_OMIT => {}
            _ => inner.set_mtime(times[1]),
        }
        inner.set_ctime(current_time);
    }
    Ok(0)
}

/// Serialize mount topology changes with removal and replacement of mount points.
static MOUNT_TOPOLOGY: crate::sync::mutex::SpinLock<()> =
    crate::sync::mutex::SpinLock::new(());

pub fn sys_mount(
    source: *const u8,
    target: *const u8,
    fstype: *const u8,
    flags: u32,
    data: usize,
) -> SysResult {
    let task = current_task().unwrap();
    if task.euid() != 0 {
        return Err(SysError::EPERM);
    }
    let flags = MountFlags::from_bits(flags).ok_or(SysError::EINVAL)?;
    if flags == MountFlags::MS_BIND {
        let _topology = MOUNT_TOPOLOGY.lock();
        let cwd = AtFlags::AT_FDCWD.bits() as isize;
        let source = at_helper(task.clone(), cwd, source, AtFlags::empty())?;
        let cover = at_helper(task.clone(), cwd, target, AtFlags::empty())?;
        return crate::fs::vfs::bind::attach(source, cover);
    }
    if flags == MountFlags::MS_PRIVATE {
        let _topology = MOUNT_TOPOLOGY.lock();
        let root = at_helper(task.clone(), AtFlags::AT_FDCWD.bits() as isize, target, AtFlags::empty())?;
        // Mounts in the single namespace are private.
        if root.is_negative() {
            return Err(SysError::ENOENT);
        }
        return if root.is_mount_root() || root.parent().is_none() { Ok(0) } else { Err(SysError::EINVAL) };
    }
    if flags == MountFlags::MS_MOVE {
        let _topology = MOUNT_TOPOLOGY.lock();
        let cwd = AtFlags::AT_FDCWD.bits() as isize;
        let root = at_helper(task.clone(), cwd, source, AtFlags::empty())?;
        let cover = at_helper(task.clone(), cwd, target, AtFlags::empty())?;
        return move_mount(&root, cover);
    }
    let supported = MountFlags::MS_RELATIME | MountFlags::MS_SILENT
        | MountFlags::MS_RDONLY | MountFlags::MS_REMOUNT;
    if !(flags - supported).is_empty() {
        return Err(SysError::EOPNOTSUPP);
    }
    if flags.contains(MountFlags::MS_REMOUNT) {
        if data != 0 {
            return Err(SysError::EOPNOTSUPP);
        }
        let _topology = MOUNT_TOPOLOGY.lock();
        let root = at_helper(task.clone(), AtFlags::AT_FDCWD.bits() as isize, target, AtFlags::empty())?;
        let covered = covered_mountpoint(&root)?;
        let mount = covered.dentry_inner().mounted.lock();
        let sb = mount.as_ref().ok_or(SysError::EINVAL)?;
        if root.inode().is_some_and(|inode| inode.downcast_ref::<Ext4Inode>().is_some())
            || sb.inner().fs_type.upgrade().is_some_and(|fs| fs.name() == "vfat")
        {
            return Err(SysError::EOPNOTSUPP);
        }
        if flags.contains(MountFlags::MS_RDONLY) && !sb.inner().mount_flags().contains(MountFlags::MS_RDONLY) {
            check_mount_idle(&root, sb)?;
        }
        sb.inner().set_mount_flags(flags - MountFlags::MS_REMOUNT);
        return Ok(0);
    }
    let (kind, options) = {
        let mut vm = task.get_vm_space().lock();
        let kind = user_path_to_string(UserPtrRaw::new(fstype), &mut vm)?;
        let options = if data == 0 {
            String::new()
        } else {
            user_path_to_string(UserPtrRaw::new(data as *const u8), &mut vm)?
        };
        (kind, options)
    };
    if kind == "vfat" {
        if !options.is_empty() {
            return Err(SysError::EOPNOTSUPP);
        }
        let _topology = MOUNT_TOPOLOGY.lock();
        let cwd = AtFlags::AT_FDCWD.bits() as isize;
        let cover = at_helper(task.clone(), cwd, target, AtFlags::empty())?;
        check_mountpoint(&cover)?;
        let source = at_helper(task.clone(), cwd, source, AtFlags::empty())?;
        let inode = source.inode().ok_or(SysError::ENOENT)?;
        let read_only = flags.contains(MountFlags::MS_RDONLY);
        let disk = match inode.downcast_arc::<crate::fs::devfs::loop_dev::LoopDevInode>() {
            Ok(device) => crate::fs::ext4::Disk::from_loop(device.pin(read_only)?),
            Err(inode) => {
                let partition = inode.downcast_arc::<crate::fs::devfs::partition::PartitionInode>()
                    .map_err(|_| SysError::ENOTBLK)?;
                crate::fs::ext4::Disk::new(partition.pin(read_only)?)
            }
        };
        let fs = crate::fs::clone_filesystem(&kind).ok_or(SysError::ENODEV)?;
        let sb = crate::fs::vfat::VfatType::attach(fs, disk, &cover, flags)?;
        crate::fs::procfs::mounts::mounted(&sb);
        cover.dentry_inner().set_mounted(Some(sb));
        return Ok(0);
    }
    if matches!(kind.as_str(), "ext2" | "ext3" | "ext4") {
        if !options.is_empty() {
            return Err(SysError::EOPNOTSUPP);
        }
        let _topology = MOUNT_TOPOLOGY.lock();
        let cwd = AtFlags::AT_FDCWD.bits() as isize;
        let cover = at_helper(task.clone(), cwd, target, AtFlags::empty())?;
        check_mountpoint(&cover)?;
        let source = at_helper(task.clone(), cwd, source, AtFlags::empty())?;
        let device = source.inode().ok_or(SysError::ENOENT)?
            .downcast_arc::<crate::fs::devfs::loop_dev::LoopDevInode>()
            .map_err(|_| SysError::ENOTBLK)?;
        let device = device.pin(flags.contains(MountFlags::MS_RDONLY))?;
        let fs = crate::fs::clone_filesystem(&kind).ok_or(SysError::ENODEV)?;
        let sb = crate::fs::ext4::Ext4FSType::create_mount(fs, device, &cover, flags)?;
        crate::fs::procfs::mounts::mounted(&sb);
        cover.dentry_inner().set_mounted(Some(sb));
        return Ok(0);
    }
    if kind != "tmpfs" {
        return Err(SysError::ENODEV);
    }
    let mut mode = 0o1777;
    let mut max_pages = None;
    for option in options.split(',').filter(|option| !option.is_empty()) {
        let (key, value) = option.split_once('=').ok_or(SysError::EINVAL)?;
        match key {
            "mode" => mode = u32::from_str_radix(value, 8).map_err(|_| SysError::EINVAL)? & 0o7777,
            "size" => {
                let (digits, multiplier) = match value.as_bytes().last() {
                    Some(b'k' | b'K') => (&value[..value.len()-1], 1 << 10),
                    Some(b'm' | b'M') => (&value[..value.len()-1], 1 << 20),
                    Some(b'g' | b'G') => (&value[..value.len()-1], 1 << 30),
                    _ => (value, 1),
                };
                let bytes = digits.parse::<usize>().ok()
                    .and_then(|n| n.checked_mul(multiplier)).ok_or(SysError::EINVAL)?;
                max_pages = (bytes != 0).then_some(bytes.div_ceil(PAGE_SIZE));
            }
            _ => return Err(SysError::EINVAL),
        }
    }
    let _topology = MOUNT_TOPOLOGY.lock();
    let mountpoint = at_helper(task.clone(), AtFlags::AT_FDCWD.bits() as isize, target, AtFlags::empty())?;
    check_mountpoint(&mountpoint)?;
    let sb = crate::fs::tmpfs::fstype::TmpFSType::create_mount(
        crate::fs::clone_filesystem("tmpfs").ok_or(SysError::ENODEV)?,
        &mountpoint.name(),
        mountpoint.parent(),
        InodeMode::from_bits_truncate(mode),
        flags,
        max_pages,
        None,
    );
    crate::fs::procfs::mounts::mounted(&sb);
    mountpoint.dentry_inner().set_mounted(Some(sb));
    Ok(0)
}

fn check_mountpoint(cover: &Arc<dyn Dentry>) -> Result<(), SysError> {
    if cover.is_negative() {
        return Err(SysError::ENOENT);
    }
    if cover.inode().ok_or(SysError::ENOENT)?.inode_type() != InodeMode::DIR {
        return Err(SysError::ENOTDIR);
    }
    if cover.is_mount_root() || cover.parent().is_none() {
        return Err(SysError::EBUSY);
    }
    Ok(())
}

fn move_mount(root: &Arc<dyn Dentry>, cover: Arc<dyn Dentry>) -> SysResult {
    if root.is_negative() || cover.is_negative() {
        return Err(SysError::ENOENT);
    }
    let parent = cover.parent().ok_or(SysError::EINVAL)?;
    if cover.is_mount_root() {
        return Err(SysError::EBUSY);
    }
    if root.inode().ok_or(SysError::ENOENT)?.inode_type().is_dir()
        != cover.inode().ok_or(SysError::ENOENT)?.inode_type().is_dir()
    {
        return Err(SysError::ENOTDIR);
    }
    let mut ancestor = Some(parent.clone());
    while let Some(dir) = ancestor {
        if Arc::ptr_eq(&dir, root) {
            return Err(SysError::EINVAL);
        }
        ancestor = dir.parent();
    }
    prune_mount_cache(root);
    prune_mount_cache(&cover);
    if let Some(old_cover) = crate::fs::vfs::bind::cover_of(root.as_ref()) {
        return crate::fs::vfs::bind::move_mount(root, old_cover.as_ref(), cover);
    }
    let old_cover = covered_mountpoint(root)?;
    let mut mounted = old_cover.dentry_inner().mounted.lock();
    let sb = mounted.take().ok_or(SysError::EINVAL)?;
    old_cover.dentry_inner().has_mount.store(false, core::sync::atomic::Ordering::Release);
    drop(mounted);
    root.relocate(&parent, cover.name());
    cover.dentry_inner().set_mounted(Some(sb));
    Ok(0)
}

pub fn sys_umount2(target: *const u8, flags: u32) -> SysResult {
    let task = current_task().unwrap();
    if task.euid() != 0 {
        return Err(SysError::EPERM);
    }
    if flags != 0 {
        return Err(SysError::EINVAL);
    }
    let _topology = MOUNT_TOPOLOGY.lock();
    let root = at_helper(task.clone(), AtFlags::AT_FDCWD.bits() as isize, target, AtFlags::empty())?;
    if let Some(cover) = crate::fs::vfs::bind::cover_of(root.as_ref()) {
        prune_mount_cache(&root);
        return crate::fs::vfs::bind::detach(&root, cover.as_ref());
    }
    let covered = covered_mountpoint(&root)?;
    let mut mounted = covered.dentry_inner().mounted.lock();
    check_mount_idle(&root, mounted.as_ref().ok_or(SysError::EINVAL)?)?;
    let sb = mounted.take().ok_or(SysError::EINVAL)?;
    dentry::invalidate_parent();
    covered.dentry_inner().has_mount.store(false, core::sync::atomic::Ordering::Release);
    sb.root().dentry_inner().is_mount_root_flag.store(false, core::sync::atomic::Ordering::Release);
    crate::fs::procfs::mounts::unmounted(&sb);
    drop(mounted);
    drop(root);
    sb.finish_unmount()?;
    Ok(0)
}

fn covered_mountpoint(root: &Arc<dyn Dentry>) -> Result<Arc<dyn Dentry>, SysError> {
    if root.is_negative() {
        return Err(SysError::ENOENT);
    }
    if !root.is_mount_root() {
        return Err(SysError::EINVAL);
    }
    root.parent().and_then(|dir| dir.get_child(&root.name())).ok_or(SysError::EINVAL)
}

fn check_mount_idle(root: &Arc<dyn Dentry>, sb: &Arc<dyn crate::fs::SuperBlock>) -> Result<(), SysError> {
    prune_mount_cache(root);
    // The mounted directory owns the filesystem. Open files pin the superblock,
    // including those that have already been unlinked from the directory tree.
    if Arc::strong_count(sb) > 1 || Arc::strong_count(root) > 2 || root.mount_tree_busy() {
        return Err(SysError::EBUSY);
    }
    Ok(())
}

fn prune_mount_cache(root: &Arc<dyn Dentry>) {
    let path = root.path();
    crate::fs::vfs::DCACHE.lock().retain(|cached, _| {
        cached != &path && !cached.strip_prefix(&path).is_some_and(|suffix| suffix.starts_with('/'))
    });
}

/// syscall: ioctl
pub fn sys_ioctl(fd: usize, cmd: usize, arg: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    // early match
    match cmd {
        BLKSSZGET => return Ok(BLOCK_SIZE as isize),
        _ => {}
    }
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    file.ioctl(cmd, arg)
}

/* torvalds/linux/include/uapi/asm-generic/fcntl.h */
#[derive(FromRepr, Debug, Eq, PartialEq, Clone, Copy, Default)]
#[allow(non_camel_case_types)]
#[allow(missing_docs)]
#[repr(isize)]
pub enum FcntlOp {
    F_DUPFD = 0,
    F_GETFD = 1,
    F_SETFD = 2,
    F_GETFL = 3,
    F_SETFL = 4,
    F_GETLK	= 5,
    F_SETLK	= 6,
    F_SETLKW = 7,
    F_SETOWN = 8,	/* for sockets. */
    F_GETOWN = 9,	/* for sockets. */
    F_SETSIG = 10,	/* for sockets. */
    F_GETSIG = 11,	/* for sockets. */
    F_GETLK64 = 12,	/*  using 'struct flock64' */
    F_SETLK64 = 13,
    F_SETLKW64 = 14,
    F_SETOWN_EX = 15,
    F_GETOWN_EX	= 16,
    F_GETOWNER_UIDS	= 17,
    F_DUPFD_CLOEXEC = 1030,
    F_SETPIPE_SZ = 1031,
    F_GETPIPE_SZ = 1032,
    F_ADD_SEALS = 1033,
    F_GET_SEALS = 1034,
    #[default]
    F_UNIMPL,
}

/// syscall: fcntl
pub fn sys_fnctl(fd: usize, op: isize, arg: usize) -> SysResult {
    let op = FcntlOp::from_repr(op).unwrap_or_default();
    let task = current_task().unwrap().clone();
    log::debug!("[fcntl] op {:?}", op);
    match op {
        FcntlOp::F_DUPFD => {
            // Duplicate the file descriptor fd using the lowest-numbered
            // available file descriptor greater than or equal to arg.
            let new_fd = task.with_mut_fd_table(|t| t.dup_with_bound(fd, arg, OpenFlags::empty().into()))?;
            Ok(new_fd as isize)
        }
        FcntlOp::F_DUPFD_CLOEXEC => {
            // As for F_DUPFD, but additionally set the close-on-exec flag
            // for the duplicate file descriptor.
            let new_fd = task.with_mut_fd_table(|t| t.dup_with_bound(fd, arg, OpenFlags::O_CLOEXEC.into()))?;
            Ok(new_fd as isize)
        }
        FcntlOp::F_GETFD => {
            // Return (as the function result) the file descriptor flags;
            // arg is ignored.
            let fd_info = task.with_fd_table(|t| t.get_fd_info(fd))?;
            Ok(fd_info.flags().bits() as isize)
        }
        FcntlOp::F_SETFD => {
            let fd_flags = FdFlags::from_bits_truncate(arg as u8);
            task.with_mut_fd_table(|table| {
                let fd_info = table.get_mut_fd_info(fd)?;
                fd_info.set_flags(fd_flags);
                Ok(0)
            })
        }
        FcntlOp::F_GETFL => {
            let file = task.with_fd_table(|table| table.get_file(fd))?;
            Ok(file.flags().bits() as _)
        }
        FcntlOp::F_SETFL => {
            let flags = OpenFlags::from_bits_truncate(arg as _);
            let mask = OpenFlags::O_APPEND | OpenFlags::O_ASYNC | 
                OpenFlags::O_DIRECT | OpenFlags::O_NOATIME | OpenFlags::O_NONBLOCK;
            log::debug!("set flags {:?}, {:#x} ,raw flags {:#x}", flags, flags.bits(), arg);
            let file = task.with_fd_table(|table| table.get_file(fd))?;
            let old_flags = file.flags();
            file.set_flags(old_flags.masked_set_flags(flags, mask));
            Ok(0)
        }
        FcntlOp::F_ADD_SEALS | FcntlOp::F_GET_SEALS => {
            let file = task.with_fd_table(|table| table.get_file(fd))?;
            let inode = file.inode()?;
            let tmp = inode.downcast_ref::<TmpInode>().ok_or(SysError::EINVAL)?;
            if op == FcntlOp::F_GET_SEALS {
                return Ok(tmp.seals()? as isize);
            }
            if !file.writable() || file.flags().contains(OpenFlags::O_PATH) {
                return Err(SysError::EPERM);
            }
            tmp.add_seals(arg as u32)?;
            Ok(0)
        }
        _ => {
            log::warn!("fcntl cmd: {op:?} not implemented");
            Ok(0)
        }
    }
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
#[allow(missing_docs)]
pub struct IoVec {
    pub base: usize,
    pub len: usize,
}

pub const IOV_MAX: usize = 1024;
const FAST_IOV_STACK: usize = 16;

// Borrow only a synchronous ext4 regular file on one CPU. No reference
// escapes this call. A miss (including a special inode) has not copied
// data or changed an offset and can use the regular descriptor path.
#[cfg(not(feature = "smp"))]
#[inline]
pub(crate) fn positioned_ext4<const WRITE: bool, const VECTOR: bool>(
    task: &TaskControlBlock, fd: usize, addr: usize, count: usize, offset: usize,
) -> Option<SysResult> {
    use crate::fs::ext4::Ext4File;
    if (offset as isize) < 0 || VECTOR && (count != 1 || addr & 7 != 0) {
        return None;
    }
    task.with_fd_table(|table| {
        let file = table.get_file_ref(fd).ok()?.downcast_ref::<Ext4File>()?;
        if !file.regular_io(WRITE) { return None; }
        // Only the full vector dispatcher knows whether RWF_NOAPPEND
        // overrides O_APPEND for this individual call.
        if VECTOR && WRITE && file.flags().contains(OpenFlags::O_APPEND) { return None; }
        if !VECTOR {
            if let Some(n) = file.try_initial(task, fd, addr, count, Some(offset), WRITE) {
                return Some(Ok(n));
            }
        }
        // Snapshot the pair before a read can overwrite the vector itself.
        let (addr, len) = if VECTOR {
            let v = {
                let mut vm = task.get_vm_space().lock();
                let Some(p) = UserPtrRaw::new(addr as *const IoVec).ensure_read(&mut vm)
                    else { return Some(Err(SysError::EFAULT)); };
                *p.to_ref()
            };
            if let Some(n) = file.try_initial(task, fd, v.base, v.len, Some(offset), WRITE) {
                return Some(Ok(n));
            }
            (v.base, v.len)
        } else {
            (addr, count)
        };
        let mut vm = task.get_vm_space().lock();
        if len == 0 { return Some(Ok(0)); }
        if len > isize::MAX as usize - offset { return Some(Err(SysError::EINVAL)); }
        let slice = UserSliceRaw::new(addr as *mut u8, len);
        let done = if WRITE {
            let Some(buf) = slice.ensure_read(&mut vm) else { return Some(Err(SysError::EFAULT)); };
            drop(vm);
            file.sync_write_at(offset, buf.to_ref())?
        } else {
            let Some(buf) = slice.ensure_write(&mut vm) else { return Some(Err(SysError::EFAULT)); };
            drop(vm);
            file.sync_read_at(offset, buf.to_mut())?
        };
        if !VECTOR && len <= PAGE_SIZE && done == Ok(len) {
            file.arm_io(task, fd, addr, len, WRITE);
        }
        Some(done.map(|n| n as isize))
    })
}

/// Synchronous fast-path for `pread64` on cached regular files (Ext4File / TmpFile).
pub fn try_sync_pread(fd: usize, buf: usize, count: usize, offset: usize) -> Option<SysResult> {
    let task = current_task().unwrap();
    #[cfg(not(feature = "smp"))]
    if let Some(result) = positioned_ext4::<false, false>(task, fd, buf, count, offset) {
        return Some(result);
    }
    let file = match task.with_fd_table(|t| t.get_readable_file(fd)) {
        Ok(f) => f,
        Err(e) => return Some(Err(e)),
    };
    if (offset as isize) < 0 {
        return Some(Err(SysError::EINVAL));
    }
    match file.inode() {
        Ok(inode) if inode.inode_type().contains(InodeMode::DIR) => return Some(Err(SysError::EISDIR)),
        Err(e) => return Some(Err(e)),
        _ => {}
    }
    let Some(user_buf) = UserSliceRaw::new(buf as *mut u8, count)
        .ensure_write(&mut task.get_vm_space().lock())
    else {
        return Some(Err(SysError::EFAULT));
    };
    file.sync_read_at(offset, user_buf.to_mut())
        .map(|res| res.map(|n| n as isize))
}

/// Synchronous fast-path for `pwrite64` on cached regular files (Ext4File / TmpFile).
pub fn try_sync_pwrite(fd: usize, buf: usize, count: usize, offset: usize) -> Option<SysResult> {
    let task = current_task().unwrap();
    #[cfg(not(feature = "smp"))]
    if let Some(result) = positioned_ext4::<true, false>(task, fd, buf, count, offset) {
        return Some(result);
    }
    let file = match task.with_fd_table(|t| t.get_writable_file(fd)) {
        Ok(f) => f,
        Err(e) => return Some(Err(e)),
    };
    let Some(user_buf) = UserSliceRaw::new(buf as *mut u8, count)
        .ensure_read(&mut task.get_vm_space().lock())
    else {
        return Some(Err(SysError::EINVAL));
    };
    file.sync_write_at(offset, user_buf.to_ref())
        .map(|res| res.map(|n| n as isize))
}

/// Report one event per successful vector operation, including a short
/// transfer. The caller owns the description and holds no VM or fd lock.
#[inline]
fn finish_vector(file: &Arc<dyn File>, n: usize, write: bool) -> SysResult {
    if n != 0 && fanotify::has_groups() {
        fanotify::emit(file, if write { fanotify::MODIFY } else { fanotify::ACCESS });
    }
    Ok(n as isize)
}

// The fd table is locked during the initial operation. Only already
// published cache objects qualify. No promotion or allocation here.
#[cfg(not(feature = "smp"))]
fn try_cache_read(task: &TaskControlBlock, fd: usize, file: &dyn File, ptr: usize,
    len: usize, vector: bool) -> Option<isize>
{
    if len == 0 || len > if vector { 2 } else { PAGE_SIZE } { return None; }
    let cache = if let Some(tmp) = file.as_tmp_file() {
        tmp.readable_cache()?
    } else {
        file.downcast_ref::<crate::fs::ext4::Ext4File>()?.readable_cache()?
    };
    let pos = file.pos();
    let vm = task.get_vm_space().lock();
    let bytes = if vector { len * size_of::<IoVec>() } else { len };
    let ram = vm.resident_buffer(ptr, bytes, !vector)?;
    let mut first = [0usize; 3];
    let done = if vector {
        // SAFETY: the descriptor array occupies one readable user page.
        let hint = &mut task.get_trap_cx().repeat;
        unsafe { read_cached_vector(&vm, cache, pos, ram, len, &mut hint.data)? }
    } else {
        // SAFETY: the complete writable output is pinned by the VM guard.
        unsafe { cache.repeat_read(pos, ram, len, &mut first)?; }
        len
    };
    file.set_pos(pos + done);
    let hint = &mut task.get_trap_cx().repeat;
    hint.fd_or_signo = fd;
    hint.address = ptr;
    hint.extra = ram;
    hint.data[0] = len;
    hint.data[1] = if vector { 2 } else { 0 };
    hint.data[2] = file.file_inner().offset.as_ptr() as usize;
    hint.data[4] = core::ptr::from_ref(cache) as usize;
    // Vector proofs own words 6 onward, including when the descriptor
    // array aliases a destination. Only scalar reads retain a page.
    if vector { hint.data[5] = 0; }
    else { hint.data[5..8].copy_from_slice(&first); }
    hint.kind = hal::trap::Repeat::FILE_IO;
    Some(done as isize)
}

// Safety: FILE_IO keeps the fd, iovec page and both checked translations
// valid for this uninterrupted UP slice. Check the full array before the
// first copy, even when it aliases a destination or the file itself.
#[cfg(not(feature = "smp"))]
#[inline]
unsafe fn repeat_vector(cache: &crate::fs::page::cache::PageCache, pos: usize,
    array: usize, count: usize, proof: &[usize; 16]) -> Option<usize>
{
    if proof[6] != count || !(1..=2).contains(&count) { return None; }
    let base = array as *const IoVec;
    let a = unsafe { base.read_unaligned() };
    if a.base != proof[7] || a.len != proof[8] { return None; }
    if count == 1 {
        if pos > isize::MAX as usize - a.len { return None; }
        unsafe { cache.transfer_one(pos, proof[11], a.len, false)?; }
        return Some(a.len);
    }
    let b = unsafe { base.add(1).read_unaligned() };
    if b.base != proof[9] || b.len != proof[10] { return None; }
    unsafe { cache.read_fragments(pos, &[(proof[11], a.len), (proof[12], b.len)]) }
}

// Safety: 'array' addresses a verified single page for the exact count
// in this UP slice. Resolve every destination before the first store.
#[cfg(not(feature = "smp"))]
#[inline(never)]
unsafe fn read_cached_vector(vm: &crate::mm::vm::UserVmSpace,
    cache: &crate::fs::page::cache::PageCache, pos: usize, array: usize, count: usize,
    proof: &mut [usize; 16])
    -> Option<usize>
{
    if !(1..=2).contains(&count) { return None; }
    let mut fragments = [(0, 0); 4];
    // A full trap, including a fault or address-space change, drops
    // this recipe. Never publish a partially validated translation.
    proof[6] = 0;
    let mut used = 0;
    let mut remaining = PAGE_SIZE;
    for i in 0..count {
        let v = unsafe { (array as *const IoVec).add(i).read_unaligned() };
        proof[7 + 2*i] = v.base;
        proof[8 + 2*i] = v.len;
        if v.len == 0 { continue; }
        remaining = remaining.checked_sub(v.len)?;
        let n = v.len.min(PAGE_SIZE - v.base % PAGE_SIZE);
        fragments[used] = (vm.resident_buffer(v.base, n, true)?, n);
        used += 1;
        if v.len != n {
            fragments[used] = (vm.resident_buffer(v.base.checked_add(n)?, v.len - n, true)?, v.len - n);
            used += 1;
        }
    }
    // A one-page piece can be repeated without another page-table
    // walk. Split and empty pieces keep the general validation path.
    if used == count && (0..count).all(|i| fragments[i].1 == proof[8 + 2*i]) {
        proof[11] = fragments[0].0;
        proof[12] = fragments[1].0;
        proof[6] = count;
    }
    if used == 1 {
        let (addr, len) = fragments[0];
        if pos > isize::MAX as usize - len { return None; }
        // SAFETY: the destination is writable. The cache checks EOF,
        // page overlap and aliasing before copying any bytes.
        unsafe { cache.transfer_one(pos, addr, len, false)?; }
        return Some(len);
    }
    unsafe { cache.read_fragments(pos, &fragments[..used]) }
}

#[inline]
pub fn try_sync_readv(fd: usize, iov: usize, count: usize) -> Option<SysResult> {
    try_vector::<false>(fd, iov, count)
}

#[inline]
pub fn try_sync_writev(fd: usize, iov: usize, count: usize) -> Option<SysResult> {
    try_vector::<true>(fd, iov, count)
}

#[inline]
fn try_vector<const WRITE: bool>(fd: usize, iov: usize, count: usize) -> Option<SysResult> {
    if count > IOV_MAX { return Some(Err(SysError::EINVAL)); }
    if count > FAST_IOV_STACK { return None; }
    let task = current_task().unwrap();
    // Match scalar I/O on UP. Immediate targets cannot suspend or
    // reenter the descriptor table. The other cases retain the owning
    // reference, and emit notifications only after releasing the lock.
    #[cfg(not(feature = "smp"))]
    if !fanotify::has_groups() {
        return task.with_fd_table(|table| {
            let file = match table.get_file_ref(fd) {
                Ok(file) => file,
                Err(e) => return Some(Err(e)),
            };
            if !WRITE && count <= 2 {
                if let Some(n) = try_cache_read(task, fd, file.as_ref(), iov, count, true) {
                    return Some(Ok(n));
                }
            }
            vector_dispatch::<WRITE>(task, file.as_ref(), iov, count, Some(fd))
                .map(|result| result.map(|n| n as isize))
        });
    }
    let file = match task.with_fd_table(|table| table.get_file(fd)) {
        Ok(file) => file,
        Err(e) => return Some(Err(e)),
    };
    let result = vector_dispatch::<WRITE>(task, file.as_ref(), iov, count, None)?;
    Some(result.and_then(|n| finish_vector(&file, n, WRITE)))
}

#[inline]
fn vector_dispatch<const WRITE: bool>(
    task: &TaskControlBlock, file: &dyn File, iov: usize, count: usize, resident_fd: Option<usize>,
) -> Option<Result<usize, SysError>> {
    use crate::fs::vfs::file::StreamTarget;
    let target = match file.checked_stream(WRITE) {
        Ok(_) if count == 0 => return Some(Ok(0)),
        Ok(StreamTarget::Immediate(io)) => io,
        Ok(StreamTarget::ZeroRead(file, _)) => file,
        Ok(StreamTarget::Null(file)) => file,
        Ok(StreamTarget::Pipe(_) | StreamTarget::Deferred(_)) => return None,
        Err(e) => return Some(Err(e)),
    };
    // Most buffered stdio transfers have one or two pieces. Never create
    // a waker or enter the executor for an immediate file.
    let result = if !cfg!(feature = "smp") && count <= 2 {
        vector_pair::<WRITE>(task, target, iov, count, file, resident_fd)
    } else {
        vector_now::<WRITE, FAST_IOV_STACK>(task, target, iov, count)
    };
    Some(result)
}

// An iovec often describes buffered bytes and one caller fragment.
// Snapshot both descriptors before resolving either destination, and
// validate both pieces before committing any file offset or data change.
#[inline(never)]
fn vector_pair<const WRITE: bool>(
    task: &TaskControlBlock, io: &dyn crate::fs::vfs::file::ImmediateIo,
    iov: usize, count: usize, _file: &dyn File, _resident_fd: Option<usize>,
) -> Result<usize, SysError> {
    let mut vm = task.get_vm_space().lock();
    let (mut a, mut b) = {
        let bytes = count * size_of::<IoVec>();
        let input = UserSliceRaw::new(iov as *const u8, bytes)
            .ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
        let base = input.to_ref().as_ptr().cast::<IoVec>();
        // SAFETY: the complete array is readable and IoVec has no padding.
        // Keep native loads separate from the slow packed ABI on RV64.
        unsafe {
            if base.is_aligned() && count == 2 {
                (base.read_volatile(), base.add(1).read_volatile())
            } else {
                let first = base.read_unaligned();
                let second = if count == 2 { base.add(1).read_unaligned() }
                    else { IoVec { base: 0, len: 0 } };
                (first, second)
            }
        }
    };
    let limit = i32::MAX as usize & !(PAGE_SIZE - 1);
    if a.len > isize::MAX as usize { return Err(SysError::EINVAL); }
    a.len = a.len.min(limit);
    use crate::mm::{ReadMark, UserSlice, WriteMark};
    enum Piece {
        Input(UserSlice<u8, ReadMark>),
        Output(UserSlice<u8, WriteMark>),
        Empty,
    }
    let mut check = |entry: IoVec| -> Result<Piece, SysError> {
        let raw = UserSliceRaw::new(entry.base as *const u8, entry.len);
        Ok(if entry.len == 0 { Piece::Empty }
            else if WRITE { Piece::Input(raw.ensure_read(&mut vm).ok_or(SysError::EFAULT)?) }
            else { Piece::Output(raw.ensure_write(&mut vm).ok_or(SysError::EFAULT)?) })
    };
    let first = check(a)?;
    if b.len > isize::MAX as usize { return Err(SysError::EINVAL); }
    b.len = b.len.min(limit - a.len);
    let second = check(b)?;
    drop(vm);
    // Both inputs have passed the ordinary iovec and access checks.
    // Only combine appends to an unmapped page. A miss has no effects.
    #[cfg(not(feature = "smp"))]
    if WRITE {
        if let (Piece::Input(left), Piece::Input(right)) = (&first, &second) {
            if let Some(tmp) = _file.as_tmp_file() {
                if let Some(n) = tmp.try_append_pair(left.to_ref(), right.to_ref()) {
                    // Only the non-notifying path with the fd table still
                    // locked can arm this hint. Never reuse a clamped input.
                    if let Some(fd) = _resident_fd.filter(|_| iov & 7 == 0 && n <= PAGE_SIZE) {
                        let h = &mut task.get_trap_cx().repeat;
                        h.fd_or_signo = fd;
                        h.address = iov;
                        h.extra = core::ptr::from_ref(tmp) as usize;
                        h.data[..4].copy_from_slice(&[a.base, a.len, b.base, b.len]);
                        h.kind = hal::trap::Repeat::TMP_IOV;
                    }
                    return Ok(n);
                }
            }
        }
    }
    // The fallback handles mapped aliases and short writes in order.
    let transfer = |piece| match piece {
        Piece::Input(src) => io.write_now(src.to_ref()),
        Piece::Output(dst) => io.read_now(dst.to_mut()),
        Piece::Empty => Ok(0),
    };
    let n = transfer(first)?;
    if n != a.len || b.len == 0 { return Ok(n); }
    match transfer(second) {
        Ok(m) => Ok(n + m),
        Err(e) if n == 0 => Err(e),
        Err(_) => Ok(n),
    }
}

#[inline(never)]
fn vector_now<const WRITE: bool, const N: usize>(
    task: &TaskControlBlock, io: &dyn crate::fs::vfs::file::ImmediateIo,
    iov: usize, count: usize,
) -> Result<usize, SysError> {
    let limit = i32::MAX as usize & !(PAGE_SIZE - 1);
    use crate::mm::{ReadMark, UserSlice, WriteMark};
    enum Piece {
        Input(UserSlice<u8, ReadMark>),
        Output(UserSlice<u8, WriteMark>),
    }
    let mut pieces = core::array::from_fn::<_, N, _>(|_| None);
    let mut batch = [IoVec { base: 0, len: 0 }; N];
    let batch = &mut batch[..count];
    {
        let mut vm = task.get_vm_space().lock();
        // Snapshot all entries first. The first read may overwrite the
        // vector itself. User memory need not be aligned to a Rust IoVec.
        let bytes = count * size_of::<IoVec>();
        let input = UserSliceRaw::new(iov as *const u8, bytes)
            .ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
        unsafe {
            let src = input.to_ref().as_ptr();
            copy_nonoverlapping(src, batch.as_mut_ptr().cast::<u8>(), bytes);
        }
        let mut remaining = limit;
        for (entry, slot) in batch.iter_mut().zip(&mut pieces) {
            if entry.len > isize::MAX as usize { return Err(SysError::EINVAL); }
            entry.len = entry.len.min(remaining);
            if entry.len == 0 { continue; }
            remaining -= entry.len;
            let raw = UserSliceRaw::new(entry.base as *const u8, entry.len);
            *slot = Some(if WRITE {
                Piece::Input(raw.ensure_read(&mut vm).ok_or(SysError::EFAULT)?)
            } else {
                Piece::Output(raw.ensure_write(&mut vm).ok_or(SysError::EFAULT)?)
            });
        }
    }
    let mut done = 0;
    for (entry, piece) in batch.iter().zip(pieces) {
        // Materialize only one slice at a time, even if buffers overlap.
        let result = match piece {
            None => continue,
            Some(Piece::Input(data)) => io.write_now(data.to_ref()),
            Some(Piece::Output(data)) => io.read_now(data.to_mut()),
        };
        match result {
            Ok(n) => {
                done += n;
                if n < entry.len { break; }
            }
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        }
    }
    Ok(done)
}

/// Synchronous fast-path for `preadv` (`flags == 0`) on cached regular files.
pub fn try_sync_preadv(fd: usize, iov: usize, iovcnt: usize, offset: usize) -> Option<SysResult> {
    if iovcnt > IOV_MAX || (offset as isize) < 0 {
        return Some(Err(SysError::EINVAL));
    }
    if iovcnt > FAST_IOV_STACK {
        return None;
    }
    let task = current_task().unwrap();
    #[cfg(not(feature = "smp"))]
    if let Some(result) = positioned_ext4::<false, true>(task, fd, iov, iovcnt, offset) {
        return Some(result);
    }
    let file = match task.with_fd_table(|t| t.get_readable_file(fd)) {
        Ok(f) => f,
        Err(e) => return Some(Err(e)),
    };
    match file.inode() {
        Ok(inode) => {
            if let Err(e) = inode.inode_type().is_dir_err() {
                return Some(Err(e));
            }
        }
        Err(e) => return Some(Err(e)),
    }
    let mut local_iov = [IoVec { base: 0, len: 0 }; FAST_IOV_STACK];
    {
        let mut vm = task.get_vm_space().lock();
        let Some(iovs) = UserSliceRaw::new(iov as *const IoVec, iovcnt).ensure_read(&mut vm) else {
            return Some(Err(SysError::EFAULT));
        };
        local_iov[..iovcnt].copy_from_slice(iovs.to_ref());
    }
    let mut total_len = 0usize;
    let mut current_offset = offset;
    for entry in &local_iov[..iovcnt] {
        if entry.len == 0 {
            continue;
        }
        if (entry.len as isize) < 0 {
            return Some(Err(SysError::EINVAL));
        }
        let Some(iov_buf) = UserSliceRaw::new(entry.base as *mut u8, entry.len)
            .ensure_write(&mut task.get_vm_space().lock())
        else {
            return Some(Err(SysError::EFAULT));
        };
        let ret = match file.sync_read_at(current_offset, iov_buf.to_mut()) {
            Some(Ok(n)) => n,
            Some(Err(e)) => return Some(Err(e)),
            None if total_len == 0 => return None,
            None => break,
        };
        if ret == 0 {
            break;
        }
        total_len += ret;
        current_offset += ret;
    }
    Some(Ok(total_len as isize))
}

/// Synchronous fast-path for `pwritev` (`flags == 0`) on cached regular files.
pub fn try_sync_pwritev(fd: usize, iov: usize, iovcnt: usize, offset: usize) -> Option<SysResult> {
    if iovcnt > IOV_MAX || (offset as isize) < 0 {
        return Some(Err(SysError::EINVAL));
    }
    if iovcnt > FAST_IOV_STACK {
        return None;
    }
    let task = current_task().unwrap();
    #[cfg(not(feature = "smp"))]
    if let Some(result) = positioned_ext4::<true, true>(task, fd, iov, iovcnt, offset) {
        return Some(result);
    }
    let file = match task.with_fd_table(|t| t.get_writable_file(fd)) {
        Ok(f) => f,
        Err(e) => return Some(Err(e)),
    };
    if file.flags().contains(OpenFlags::O_APPEND) { return None; }
    match file.inode() {
        Ok(inode) if inode.inode_type() == InodeMode::DIR => return Some(Err(SysError::EISDIR)),
        Err(e) => return Some(Err(e)),
        _ => {}
    }
    let mut local_iov = [IoVec { base: 0, len: 0 }; FAST_IOV_STACK];
    {
        let mut vm = task.get_vm_space().lock();
        let Some(iovs) = UserSliceRaw::new(iov as *const IoVec, iovcnt).ensure_read(&mut vm) else {
            return Some(Err(SysError::EFAULT));
        };
        local_iov[..iovcnt].copy_from_slice(iovs.to_ref());
    }
    let mut total_len = 0usize;
    let mut current_offset = offset;
    for entry in &local_iov[..iovcnt] {
        if entry.len == 0 {
            continue;
        }
        if (entry.len as isize) < 0 || total_len.checked_add(entry.len).is_none() {
            return Some(Err(SysError::EINVAL));
        }
        let Some(iov_buf) = UserSliceRaw::new(entry.base as *const u8, entry.len)
            .ensure_read(&mut task.get_vm_space().lock())
        else {
            return Some(Err(SysError::EFAULT));
        };
        let ret = match file.sync_write_at(current_offset, iov_buf.to_ref()) {
            Some(Ok(n)) => n,
            Some(Err(e)) => return Some(Err(e)),
            None if total_len == 0 => return None,
            None => break,
        };
        total_len += ret;
        current_offset += ret;
    }
    Some(Ok(total_len as isize))
}

/// Copy descriptors before the first transfer or suspension. Never retain
/// a view into the user's iovec (which may itself be a destination).
fn snapshot_vector(iov: usize, count: usize) -> Result<Vec<IoVec>, SysError> {
    if count > IOV_MAX { return Err(SysError::EINVAL); }
    if count == 0 { return Ok(Vec::new()); }
    let mut entries = Vec::<IoVec>::new();
    entries.try_reserve_exact(count).map_err(|_| SysError::ENOMEM)?;
    let task = current_task().unwrap();
    let mut vm = task.get_vm_space().lock();
    let bytes = count * size_of::<IoVec>();
    let src = UserSliceRaw::new(iov as *const u8, bytes)
        .ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
    // IoVec is a repr(C) pair of usize. Unaligned source, fully initialized
    // destination, and the prior IOV_MAX check bounds the byte count.
    unsafe {
        copy_nonoverlapping(src.to_ref().as_ptr(), entries.as_mut_ptr().cast::<u8>(), bytes);
        entries.set_len(count);
    }
    let mut left = i32::MAX as usize & !(PAGE_SIZE - 1);
    for v in &mut entries {
        if v.len > isize::MAX as usize { return Err(SysError::EINVAL); }
        v.len = v.len.min(left);
        left -= v.len;
    }
    entries.retain(|v| v.len != 0);
    Ok(entries)
}

async fn pipe_vector(
    pipe: &crate::fs::pipefs::PipeFile, entries: &[IoVec], write: bool,
) -> Result<usize, SysError> {
    use crate::fs::vfs::file::PollIo;
    // Short writes are indivisible across the entire vector. Keep only
    // bounded kernel storage while blocked, and refill after each wakeup.
    let mut packet = Vec::new();
    if write && entries.len() > 1 {
        let total = entries.iter().map(|v| v.len).sum::<usize>();
        if total <= PAGE_SIZE {
            packet.try_reserve_exact(total).map_err(|_| SysError::ENOMEM)?;
            packet.resize(total, 0u8);
        }
    }
    read_with_signals(poll_fn(|cx| {
        let task = current_task().unwrap();
        if !packet.is_empty() {
            let mut vm = task.get_vm_space().lock();
            let mut pos = 0;
            for entry in entries {
                let input = UserSliceRaw::new(entry.base as *const u8, entry.len)
                    .ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
                packet[pos..pos + entry.len].copy_from_slice(input.to_ref());
                pos += entry.len;
            }
            drop(vm);
            return pipe.poll_write(cx, &packet);
        }
        let mut done = 0;
        for entry in entries {
            let raw = UserSliceRaw::new(entry.base as *const u8, entry.len);
            let result = if write {
                let input = raw.ensure_read(&mut task.get_vm_space().lock());
                match input {
                    Some(src) => pipe.poll_write(cx, src.to_ref()),
                    None => Poll::Ready(Err(SysError::EFAULT)),
                }
            } else {
                let output = raw.ensure_write(&mut task.get_vm_space().lock());
                match output {
                    Some(dst) => pipe.poll_read(cx, dst.to_mut()),
                    None => Poll::Ready(Err(SysError::EFAULT)),
                }
            };
            match result {
                Poll::Ready(Ok(n)) => {
                    done += n;
                    if n < entry.len { break; }
                }
                // Once bytes have moved, do not wait for a later piece
                // and do not replay an already consumed prefix.
                other if done == 0 => return other,
                _ => break,
            }
        }
        Poll::Ready(Ok(done))
    })).await
}

pub async fn sys_readv(fd: usize, iov: usize, iovcnt: usize) -> SysResult {
    let task = current_task().unwrap();
    let file = task.with_fd_table(|t| t.get_readable_file(fd))?;
    let entries = snapshot_vector(iov, iovcnt)?;
    if let Some(pipe) = file.downcast_ref::<crate::fs::pipefs::PipeFile>() {
        return finish_vector(&file, pipe_vector(pipe, &entries, false).await?, false);
    }
    let mut total = 0;
    for entry in &entries {
        let output = UserSliceRaw::new(entry.base as *mut u8, entry.len)
            .ensure_write(&mut task.get_vm_space().lock());
        let result = match output {
            Some(dst) => file.read(dst.to_mut()).await,
            None => Err(SysError::EFAULT),
        };
        match result {
            Ok(n) => {
                total += n;
                if n < entry.len { break; }
            }
            Err(e) if total == 0 => return Err(e),
            Err(_) => break,
        }
    }
    finish_vector(&file, total, false)
}

pub async fn sys_writev(fd: usize, iov: usize, iovcnt: usize) -> SysResult {
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_writable_file(fd))?;
    let entries = snapshot_vector(iov, iovcnt)?;
    if let Some(pipe) = file.downcast_ref::<crate::fs::pipefs::PipeFile>() {
        return finish_vector(&file, pipe_vector(pipe, &entries, true).await?, true);
    }
    let mut written = 0;
    for entry in &entries {
        let data = UserSliceRaw::new(entry.base as *const u8, entry.len)
            .ensure_read(&mut task.get_vm_space().lock());
        let result = match data {
            Some(src) => file.write(src.to_ref()).await,
            None => Err(SysError::EFAULT),
        };
        match result {
            Ok(n) => {
                written += n;
                if n < entry.len { break; }
            }
            Err(e) if written == 0 => return Err(e),
            Err(_) => break,
        }
    }
    finish_vector(&file, written, true)
}

/// pread() reads up to count bytes from file descriptor fd at offset
/// offset (from the start of the file) into the buffer starting at buf.  
/// The file offset is not changed.
/// TODOS: now mostly copy from sys_read; need to deal with file offset under multi-thread
/// UGLY: now reset file offset, try to add a read_at method for file?
pub async fn sys_pread(fd: usize, buf: usize, count: usize, offset: usize) -> SysResult {
    let task = current_task().unwrap();
    log::debug!("[sys_pread] task {} try to read fd {} to buf {:#x} at offset {}, len {}", task.tid(), fd, buf, offset, count);
    let file = task.with_fd_table(|t| t.get_readable_file(fd))?;
    if (offset as isize) < 0 {
        return Err(SysError::EINVAL);
    }
    if file.inode()?.inode_type().contains(InodeMode::DIR) {
        return Err(SysError::EISDIR);
    }
    let user_buf =
        UserSliceRaw::new(buf as *mut u8, count)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
    let ret = match file.sync_read_at(offset, user_buf.to_mut()) {
        Some(res) => res?,
        None => file.read_at(offset, user_buf.to_mut()).await?,
    };
    Ok(ret as isize)
}

/// pwrite() writes up to count bytes from the buffer starting at buf 
/// to the file descriptor fd at offset offset. 
/// The file offset is not changed.
/// NOTICE: see pread
pub async fn sys_pwrite(fd: usize, buf: usize, count: usize, offset: usize) -> SysResult {
    let task = current_task().unwrap();
    log::debug!("[sys_pwrite] task {} try to read fd {} to buf {:#x} at offset {}, len {}", task.tid(), fd, buf, offset, count);
    let file = task.with_fd_table(|t| t.get_writable_file(fd))?;
    let user_buf = 
        UserSliceRaw::new(buf as *mut u8, count)
            .ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EINVAL)?;
    let ret = match file.sync_write_at(offset, user_buf.to_ref()) {
        Some(res) => res?,
        None => file.write_at(offset, user_buf.to_ref()).await?,
    };
    log::debug!("finish pwrite return {}", ret);
    Ok(ret as isize)
}

/// The preadv() system call combines the functionality of readv() and pread(2).
///  It performs the same task as readv(), but adds a fourth argument, offset, 
/// which specifies the file offset at which the input operation is to be performed.
pub async fn sys_preadv(fd: usize, iov: usize, iovcnt: usize, offset: usize) -> SysResult {
    if (offset as isize) < 0 { return Err(SysError::EINVAL); }
    sys_preadv2(fd, iov, iovcnt, offset, 0).await
}

/// The pwritev() system call combines the functionality of writev() and pwrite(2). 
/// It performs the same task as writev(), but adds a fourth argument, offset, 
/// which specifies the file offset at which the output operation is to be performed.
pub async fn sys_pwritev(fd: usize, iov: usize, iovcnt: usize, offset: usize) -> SysResult {
    if (offset as isize) < 0 { return Err(SysError::EINVAL); }
    sys_pwritev2(fd, iov, iovcnt, offset, 0).await
}


/// Only v2 uses -1 for the open description's shared offset. In the
/// raw 64-bit ABI the offset is argument 3 and flags are argument 5.
pub async fn sys_preadv2(fd: usize, iov: usize, iovcnt: usize, offset: usize, flags: i32) -> SysResult {
    vector_v2::<false>(fd, iov, iovcnt, offset, flags).await
}

pub async fn sys_pwritev2(fd: usize, iov: usize, iovcnt: usize, offset: usize, flags: i32) -> SysResult {
    vector_v2::<true>(fd, iov, iovcnt, offset, flags).await
}

async fn vector_v2<const WRITE: bool>(
    fd: usize, iov: usize, count: usize, offset: usize, flags: i32,
) -> SysResult {
    let shared = offset == usize::MAX;
    if !shared && (offset as isize) < 0 { return Err(SysError::EINVAL); }
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|table| table.get_file(fd))?;
    // Positioned operations require a seekable description even if this
    // is the wrong end of the pipe. -1 retains the ordinary stream rules.
    if !shared && file.downcast_ref::<crate::fs::pipefs::PipeFile>().is_some() {
        return Err(SysError::ESPIPE);
    }
    if !file.allows_stream(WRITE) { return Err(SysError::EBADF); }
    let flags = RwfFlags::from_bits(flags).ok_or(SysError::EOPNOTSUPP)?;
    if flags.intersects(RwfFlags::RWF_NOWAIT | RwfFlags::RWF_ATOMIC | RwfFlags::RWF_DONTCACHE) {
        return Err(SysError::EOPNOTSUPP);
    }
    if flags.contains(RwfFlags::RWF_APPEND | RwfFlags::RWF_NOAPPEND) {
        return Err(SysError::EINVAL);
    }
    let append = WRITE && flags.contains(RwfFlags::RWF_APPEND);
    let suppress = WRITE && flags.contains(RwfFlags::RWF_NOAPPEND);
    let sync = WRITE && flags.intersects(RwfFlags::RWF_SYNC | RwfFlags::RWF_DSYNC);
    if shared && !append && !suppress && !sync {
        // Keep non-seekable I/O, pipe atomicity, notifications, vector
        // snapshots and partial transfers identical to readv/writev.
        drop(file);
        if let Some(result) = try_vector::<WRITE>(fd, iov, count) { return result; }
        return if WRITE { sys_writev(fd, iov, count).await } else { sys_readv(fd, iov, count).await };
    }

    let inode = file.inode()?;
    inode.inode_type().is_dir_err()?;
    let entries = snapshot_vector(iov, count)?;
    // Append selects EOF only once. A positioned append leaves f_pos
    // untouched, while -1 publishes the position after the bytes written.
    let at_end = append || (WRITE && !suppress && file.flags().contains(OpenFlags::O_APPEND));
    let mut pos = if at_end { file.size() } else if shared { file.pos() } else { offset };
    let mut done = 0;
    for v in entries {
        let result = if pos > isize::MAX as usize - v.len {
            Err(SysError::EINVAL)
        } else if WRITE {
            let src = UserSliceRaw::new(v.base as *const u8, v.len)
                .ensure_read(&mut task.get_vm_space().lock());
            match src {
                None => Err(SysError::EFAULT),
                Some(src) => match file.sync_write_at(pos, src.to_ref()) {
                    Some(result) => result,
                    None => file.write_at(pos, src.to_ref()).await,
                },
            }
        } else {
            let dst = UserSliceRaw::new(v.base as *mut u8, v.len)
                .ensure_write(&mut task.get_vm_space().lock());
            match dst {
                None => Err(SysError::EFAULT),
                Some(dst) => match file.sync_read_at(pos, dst.to_mut()) {
                    Some(result) => result,
                    None => file.read_at(pos, dst.to_mut()).await,
                },
            }
        };
        match result {
            Ok(n) => {
                done += n;
                pos += n;
                if n < v.len { break; }
            }
            Err(error) if done == 0 => return Err(error),
            Err(_) => break,
        }
    }
    if done != 0 {
        if shared { file.set_pos(pos); }
        if sync { inode.sync()?; }
    }
    finish_vector(&file, done, WRITE)
}

/// If fd is opened for writing, the vmsplice() system call maps
/// nr_segs ranges of user memory described by iov into a pipe.  If fd
/// is opened for reading, the vmsplice() system call fills nr_segs
/// ranges of user memory described by iov from a pipe.  The file
/// descriptor fd must refer to a pipe.
/// TODOS: now write into pipe instead of mapping memory
pub async fn sys_vmsplice(fd: usize, iovs_ptr: usize, nr_segs: usize, flags: u32) -> SysResult {
    
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let flags = SpliceFlags::from_bits_truncate(flags);
    if file.inode()?.inode_type() != InodeMode::FIFO {
        return Err(SysError::EBADF);
    }
    let is_read = file.readable();
    if nr_segs > IOV_MAX {
        return Err(SysError::EINVAL);
    }

    let iovs = UserSliceRaw::new(iovs_ptr as *const IoVec, nr_segs)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;

    let mut total_size = 0usize;
    for iov in iovs.to_ref().iter() {
        if iov.len == 0 {
            continue;
        }
        log::info!("[sys_vmsplice]: ptr: {:#x}, len: {:#x}", iov.base, iov.len);
        if flags.contains(SpliceFlags::SPLICE_F_GIFT) {
            if !is_page_aligned(iov.len) | !is_page_aligned(iov.base) {
                return Err(SysError::EINVAL);
            }
        }
        let ret = if is_read {
            let iov_buf = UserSliceRaw::new(iov.base as *const u8, iov.len)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            file.read(iov_buf.to_mut()).await?
        } else {
            let iov_buf = UserSliceRaw::new(iov.base as *const u8, iov.len)
                .ensure_read(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            file.write(iov_buf.to_ref()).await?
        };
        total_size += ret;
    }
    Ok(total_size as isize)
}

/// sendfile() copies data between one file descriptor and another.
/// If offset is not NULL, then it points to a variable holding the
/// file offset from which sendfile() will start reading data from
/// in_fd.  When sendfile() returns, this variable will be set to the
/// offset of the byte following the last byte that was read. 
/// 
/// If offset is not NULL, then sendfile() does not modify the file
/// offset of in_fd; otherwise the file offset is adjusted to reflect
/// the number of bytes read from in_fd.
/// 
/// If offset is NULL, then data will be read from in_fd starting at
/// the file offset, and the file offset will be updated by the call.
pub async fn sys_sendfile(out_fd: usize, in_fd: usize, offset: usize, count: usize) -> SysResult {
    const TRANSFER_BUFFER_SIZE: usize = 64 * 1024;
    const MAX_TRANSFER_SIZE: usize = (i32::MAX as usize) & !(PAGE_SIZE - 1);

    let task = current_task().unwrap();
    let (input, output) = task.with_fd_table(|table| {
        Ok::<_, SysError>((table.get_readable_file(in_fd)?, table.get_writable_file(out_fd)?))
    })?;
    let offset = if offset == 0 {
        None
    } else {
        Some(UserPtrRaw::new(offset as *mut usize)
            .ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?)
    };
    let start = offset.as_ref().map_or_else(|| input.pos(), |pos| *pos.to_mut());
    if start > isize::MAX as usize || output.flags().contains(OpenFlags::O_APPEND) {
        return Err(SysError::EINVAL);
    }
    if count == 0 {
        return Ok(0);
    }

    let regular = input.inode().is_ok_and(|inode| {
        inode.inode_type() == InodeMode::FILE && inode.cache().is_some()
    });
    let stream = output.inode().is_ok_and(|inode| {
        matches!(inode.inode_type(), InodeMode::FIFO | InodeMode::SOCKET)
    });
    // A stream may be full after one successful write. Return its progress.
    let max_count = if stream { TRANSFER_BUFFER_SIZE } else { MAX_TRANSFER_SIZE };
    let limit = count.min(max_count).min(isize::MAX as usize - start);
    let mut buffer = vec![0u8; limit.min(TRANSFER_BUFFER_SIZE)];
    if !regular && offset.is_none() {
        // Preserve streaming reads from non-seekable file types.
        let read = input.read(&mut buffer).await?;
        return output.write(&buffer[..read]).await.map(|n| n as isize);
    }

    let mut copied = 0;
    let mut result = Ok(0);
    while copied < limit {
        let next = (limit - copied).min(buffer.len());
        let read = match input.read_at(start + copied, &mut buffer[..next]).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                result = Err(error);
                break;
            }
        };
        let written = match output.write(&buffer[..read]).await {
            Ok(written) => written,
            Err(error) => {
                result = Err(error);
                break;
            }
        };
        copied += written;
        if written != read || read != next {
            break;
        }
    }
    if copied == 0 {
        return result;
    }
    if let Some(position) = offset {
        position.write(start + copied);
    } else {
        input.set_pos(start + copied);
    }
    Ok(copied as isize)
}

/// splice() moves data between two file descriptors without copying
/// between kernel address space and user address space.  It transfers
/// up to size bytes of data from the file descriptor fd_in to the
/// file descriptor fd_out, where one of the file descriptors must
/// refer to a pipe.
pub async fn sys_splice(in_fd: usize, in_off_ptr: usize, out_fd: usize, out_off_ptr: usize, size: usize, _flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let in_file = task.with_fd_table(|t| t.get_readable_file(in_fd))?;
    let out_file = task.with_fd_table(|t| t.get_writable_file(out_fd))?;
    in_file.inode()?.support_splice()?;
    out_file.inode()?.support_splice()?;
    let in_is_pipe = in_file.inode()?.inode_type() == InodeMode::FIFO;
    let out_is_pipe = out_file.inode()?.inode_type() == InodeMode::FIFO;
    log::info!("in_is_pipe {in_is_pipe}, out_is_pipe {out_is_pipe}");

    // cannot refer to the same pipe
    if in_is_pipe && out_is_pipe && in_file.inode()?.inode_inner().ino == out_file.inode()?.inode_inner().ino {
        return Err(SysError::EINVAL)
    }

    let mut buf = vec![0u8; size];
    if !in_is_pipe && !out_is_pipe {
        return Err(SysError::EINVAL);
    }
    let read_size = if in_is_pipe {
        if !in_file.readable() {
            return Err(SysError::EBADF);
        }
        if in_off_ptr != 0 {
            return Err(SysError::ESPIPE);
        }
        in_file.read(&mut buf).await?
    } else {
        if in_off_ptr == 0 {
            in_file.read(&mut buf).await?
        } else {
            let in_off_ptr = UserPtrRaw::new(in_off_ptr as *mut usize)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            let in_off = in_off_ptr.to_mut();
            if (*in_off as isize) < 0 {
                return Err(SysError::EINVAL);
            }
            let read_size = in_file.read_at(*in_off, &mut buf).await?;
            *in_off += read_size;
            read_size
        }
    };

    let write_size = if out_is_pipe {
        if !out_file.writable() {
            return Err(SysError::EBADF);
        }
        if out_off_ptr != 0 {
            return Err(SysError::ESPIPE);
        }
        out_file.write(&mut buf[..read_size]).await?
    } else {
        if out_off_ptr == 0 {
            out_file.write(&buf[..read_size]).await?
        } else {
            let out_off_ptr = UserPtrRaw::new(out_off_ptr as *mut usize)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            let out_off = out_off_ptr.to_mut();
            if (*out_off as isize) < 0 {
                return Err(SysError::EINVAL);
            }
            let write_size = out_file.write_at(*out_off, &buf[..read_size]).await?;
            *out_off += write_size;
            write_size
        }
    };
    Ok(write_size as isize)
}

/// syscall: copy file range
/// It copies up to size bytes of data from the source
/// file descriptor fd_in to the target file descriptor fd_out,
/// overwriting any data that exists within the requested range of the
/// target file.
pub async fn sys_copy_file_range(
    in_fd: usize, in_off_ptr: usize, out_fd: usize, out_off_ptr: usize, len: usize, flags: u32,
) -> SysResult {
    if flags != 0 {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    let src = task.with_fd_table(|table| table.get_readable_file(in_fd))?;
    let dst = task.with_fd_table(|table| table.get_writable_file(out_fd))?;
    if dst.flags().contains(OpenFlags::O_APPEND) {
        return Err(SysError::EBADF);
    }
    let src_inode = src.inode().map_err(|_| SysError::EINVAL)?;
    let dst_inode = dst.inode().map_err(|_| SysError::EINVAL)?;
    for inode in [&src_inode, &dst_inode] {
        let kind = inode.inode_type();
        kind.is_dir_err()?;
        if kind != InodeMode::FILE || inode.cache().is_none() {
            return Err(SysError::EINVAL);
        }
    }
    dst_inode.check_write_mount()?;
    let user_offset = |address: usize| {
        if address == 0 {
            Ok(None)
        } else {
            UserPtrRaw::new(address as *mut isize).ensure_write(&mut task.get_vm_space().lock())
                .map(Some).ok_or(SysError::EFAULT)
        }
    };
    let mut src_offset = user_offset(in_off_ptr)?;
    let mut dst_offset = user_offset(out_off_ptr)?;
    let from = src_offset.as_ref().map_or(src.pos(), |ptr| *ptr.to_ref() as usize);
    let to = dst_offset.as_ref().map_or(dst.pos(), |ptr| *ptr.to_ref() as usize);
    if (from as isize) < 0 || (to as isize) < 0 {
        return Err(SysError::EINVAL);
    }
    from.checked_add(len).ok_or(SysError::EOVERFLOW)?;
    let end = to.checked_add(len).ok_or(SysError::EOVERFLOW)?;
    if end > isize::MAX as usize {
        return Err(SysError::EFBIG);
    }
    let count = len.min(src_inode.inode_inner().size().saturating_sub(from));
    if count == 0 {
        return Ok(0);
    }
    if Arc::ptr_eq(&src_inode, &dst_inode) && from < to + count && to < from + count {
        return Err(SysError::EINVAL);
    }
    // Reuse a bounded buffer. Offsets advance only by bytes written.
    let mut buf = vec![0; count.min(64 * 1024)];
    let mut copied = 0;
    while copied < count {
        let chunk = buf.len().min(count - copied);
        let nread = match src.read_at(from + copied, &mut buf[..chunk]).await {
            Ok(0) => break,
            Ok(nread) => nread,
            Err(err) if copied == 0 => return Err(err),
            Err(_) => break,
        };
        let nwritten = match dst.write_at(to + copied, &buf[..nread]).await {
            Ok(nwritten) => nwritten,
            Err(err) if copied == 0 => return Err(err),
            Err(_) => break,
        };
        copied += nwritten;
        if nwritten < nread {
            break;
        }
    }
    if let Some(ptr) = src_offset.as_mut() {
        *ptr.to_mut() = (from + copied) as isize;
    } else {
        src.set_pos(from + copied);
    }
    if let Some(ptr) = dst_offset.as_mut() {
        *ptr.to_mut() = (to + copied) as isize;
    } else {
        dst.set_pos(to + copied);
    }
    Ok(copied as isize)
}

/// syscall: linkat
/// link() creates a new link (also known as a hard link) to an existing file.
/// The linkat() system call operates in exactly the same way as link(2), 
pub fn sys_linkat(old_dirfd: isize, old_pathname: *const u8, new_dirfd: isize, new_pathname: *const u8, flags: i32) -> SysResult {
    let task = current_task().unwrap().clone();
    let at_flags = AtFlags::from_bits_truncate(flags);
    let old_dentry = at_helper(task.clone(), old_dirfd, old_pathname, at_flags)?;
    let new_dentry = at_helper(task.clone(), new_dirfd, new_pathname, at_flags)?;
    log::debug!("[sys_linkat]: try to create hard link between {} {}", old_dentry.path(), new_dentry.path());
    if old_dentry.is_negative() {
        return Err(SysError::ENOENT);
    }
    if !new_dentry.is_negative() {
        return Err(SysError::EEXIST);
    }
    let old_inode = old_dentry.inode().ok_or(SysError::ENOENT)?;
    if old_inode.inode_type() == InodeMode::DIR {
        return Err(SysError::EPERM);
    }
    let parent = new_dentry.parent().ok_or(SysError::ENOENT)?;
    let directory = parent.inode().ok_or(SysError::ENOENT)?;
    directory.check_write_mount()?;
    check_same_filesystem(old_inode.as_ref(), directory.as_ref())?;
    old_inode.link(&new_dentry.path())?;
    new_dentry.set_inode(old_inode);
    parent.add_child(new_dentry);
    Ok(0)
}

fn check_same_filesystem(
    inode: &dyn crate::fs::vfs::Inode,
    parent: &dyn crate::fs::vfs::Inode,
) -> Result<(), SysError> {
    let source = &inode.inode_inner().super_block;
    let destination = &parent.inode_inner().super_block;
    match (source, destination) {
        (Some(source), Some(destination)) if source.ptr_eq(destination) => Ok(()),
        (None, None) => Ok(()),
        _ => Err(SysError::EXDEV),
    }
}

pub const F_OK: i32 = 0;
pub const X_OK: i32 = 1;
pub const W_OK: i32 = 2;
pub const R_OK: i32 = 4;
/// syscall: faccessat
/// access() checks whether the calling process can access the file
/// pathname.  If pathname is a symbolic link, it is dereferenced.
pub const AT_EACCESS: i32 = 0x200;

pub fn sys_faccessat2(dirfd: isize, pathname: *const u8, mode: i32, flags: i32) -> SysResult {
    let lookup_flags = AtFlags::AT_EMPTY_PATH | AtFlags::AT_SYMLINK_NOFOLLOW;
    if flags & !(AT_EACCESS | lookup_flags.bits()) != 0 || mode & !(R_OK | W_OK | X_OK) != 0 {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap().clone();
    let (uid, gid) = if flags & AT_EACCESS != 0 {
        (task.euid(), task.egid())
    } else {
        (task.ruid(), task.rgid())
    };
    let at_flags = AtFlags::from_bits_truncate(flags) & lookup_flags;
    let path = if pathname.is_null() && at_flags.contains(AtFlags::AT_EMPTY_PATH) {
        String::new()
    } else {
        user_path_to_string(UserPtrRaw::new(pathname), &mut task.get_vm_space().lock())?
    };
    let dentry = if path.is_empty() && at_flags.contains(AtFlags::AT_EMPTY_PATH) {
        at_helper1(task, dirfd, &path, at_flags)?
    } else {
        resolve_search_path(&task, dirfd, &path, at_flags.contains(AtFlags::AT_SYMLINK_NOFOLLOW), (uid, gid))?
    };
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    if mode & W_OK != 0 {
        inode.check_write_mount()?;
    }
    check_mode(inode.as_ref(), (uid, gid), mode)
}

fn check_mode(inode: &dyn crate::fs::vfs::Inode, (uid, gid): (i32, i32), mode: i32) -> SysResult {
    let metadata = inode.inode_inner();
    let permissions = metadata.mode();
    if uid == 0 {
        if mode & X_OK != 0 && permissions.get_type() == InodeMode::FILE && permissions.bits() & 0o111 == 0 {
            return Err(SysError::EACCES);
        }
        return Ok(0);
    }
    let shift = if uid as u32 == metadata.uid() {
        6
    } else if gid as u32 == metadata.gid() {
        3
    } else {
        0
    };
    let allowed = (permissions.bits() >> shift) & 7;
    if allowed & mode as u32 != mode as u32 {
        return Err(SysError::EACCES);
    }
    Ok(0)
}

/// The path and descriptor interfaces resolve the same tmpfs inode.
pub fn sys_xattr(id: super::SyscallId, args: [usize; 6]) -> SysResult {
    use super::SyscallId::*;

    const XATTR_NAME_MAX: usize = 255;
    const XATTR_SIZE_MAX: usize = 65536;
    const XATTR_CREATE: usize = 1;
    const XATTR_REPLACE: usize = 2;
    let setting = matches!(id, SYSCALL_SETXATTR | SYSCALL_LSETXATTR | SYSCALL_FSETXATTR);
    let removing = matches!(id, SYSCALL_REMOVEXATTR | SYSCALL_LREMOVEXATTR | SYSCALL_FREMOVEXATTR);
    let listing = matches!(id, SYSCALL_LISTXATTR | SYSCALL_LLISTXATTR | SYSCALL_FLISTXATTR);
    let flags = args[4];
    if setting {
        if flags > XATTR_REPLACE {
            return Err(SysError::EINVAL);
        }
        if args[3] > XATTR_SIZE_MAX {
            return Err(SysError::E2BIG);
        }
    }
    let task = current_task().unwrap();
    let identity = (task.euid(), task.egid());
    let name = if listing {
        Vec::new()
    } else {
        let mut vm = task.get_vm_space().lock();
        let name = UserPtrRaw::new(args[1] as *const u8).cstr_slice(&mut vm).map_err(|error| {
            if error == SysError::ENAMETOOLONG { SysError::ERANGE } else { error }
        })?;
        let name = name.to_ref();
        if name.is_empty() || name.len() > XATTR_NAME_MAX {
            return Err(SysError::ERANGE);
        }
        if !name.starts_with(b"user.") || name.len() == b"user.".len() {
            return Err(SysError::EOPNOTSUPP);
        }
        name.to_vec()
    };

    let dentry = match id {
        SYSCALL_FSETXATTR | SYSCALL_FGETXATTR | SYSCALL_FLISTXATTR | SYSCALL_FREMOVEXATTR => {
            task.with_fd_table(|table| table.get_file(args[0]))?.dentry().ok_or(SysError::EOPNOTSUPP)?
        }
        _ => {
            if args[0] == 0 {
                return Err(SysError::EFAULT);
            }
            let path = user_path_to_string(UserPtrRaw::new(args[0] as *const u8), &mut task.get_vm_space().lock())?;
            let no_follow = matches!(id, SYSCALL_LSETXATTR | SYSCALL_LGETXATTR | SYSCALL_LLISTXATTR | SYSCALL_LREMOVEXATTR);
            resolve_search_path(&task, AtFlags::AT_FDCWD.bits() as isize, &path, no_follow, identity)?
        }
    };
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    if setting || removing {
        inode.check_write_mount()?;
    }
    let tmp = inode.downcast_ref::<TmpInode>().ok_or(SysError::EOPNOTSUPP)?;
    let metadata = inode.inode_inner();
    let mode = metadata.mode();
    if !matches!(mode.get_type(), InodeMode::DIR | InodeMode::FILE) {
        return if listing { Ok(0) } else if setting || removing { Err(SysError::EPERM) } else { Err(SysError::ENODATA) };
    }
    if setting || removing {
        if mode.get_type() == InodeMode::DIR && mode.bits() & 0o1000 != 0
            && identity.0 != 0 && identity.0 as u32 != metadata.uid()
        {
            return Err(SysError::EPERM);
        }
        check_mode(inode.as_ref(), identity, W_OK)?;
    } else if !listing {
        check_mode(inode.as_ref(), identity, R_OK)?;
    }

    if setting {
        let mut value = Vec::new();
        if args[3] != 0 {
            let mut vm = task.get_vm_space().lock();
            let buf = UserSliceRaw::new(args[2] as *const u8, args[3])
                .ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
            value.try_reserve_exact(args[3]).map_err(|_| SysError::ENOMEM)?;
            value.extend_from_slice(buf.to_ref());
        }
        let mut attrs = tmp.user_xattrs().lock();
        match (attrs.get(&name), flags) {
            (Some(_), XATTR_CREATE) => return Err(SysError::EEXIST),
            (None, XATTR_REPLACE) => return Err(SysError::ENODATA),
            _ => {}
        }
        let used: usize = attrs.iter().filter(|(key, _)| **key != name)
            .map(|(key, existing)| key.len() + 1 + existing.len()).sum();
        if used + name.len() + 1 + value.len() > 2 * XATTR_SIZE_MAX {
            return Err(SysError::ENOSPC);
        }
        attrs.insert(name, value);
        return Ok(0);
    }
    if removing {
        tmp.user_xattrs().lock().remove(&name).ok_or(SysError::ENODATA)?;
        return Ok(0);
    }

    let attrs = tmp.user_xattrs().lock();
    let (ptr, size) = if listing { (args[1], args[2]) } else { (args[2], args[3]) };
    let bytes = if listing {
        let length: usize = attrs.keys().map(|key| key.len() + 1).sum();
        if length > XATTR_SIZE_MAX {
            return Err(SysError::E2BIG);
        }
        let mut names = Vec::new();
        names.try_reserve_exact(length).map_err(|_| SysError::ENOMEM)?;
        for key in attrs.keys() {
            names.extend_from_slice(key);
            names.push(0);
        }
        names
    } else {
        attrs.get(&name).ok_or(SysError::ENODATA)?.clone()
    };
    drop(attrs);
    if size != 0 && !bytes.is_empty() {
        if size < bytes.len() {
            return Err(SysError::ERANGE);
        }
        let mut vm = task.get_vm_space().lock();
        UserSliceRaw::new(ptr as *mut u8, bytes.len()).ensure_write(&mut vm)
            .ok_or(SysError::EFAULT)?.to_mut().copy_from_slice(&bytes);
    }
    Ok(bytes.len() as isize)
}

/// Search the actual directory components before processing '..' or following a link.
fn resolve_search_path(
    task: &Arc<TaskControlBlock>,
    dirfd: isize,
    path: &str,
    no_follow: bool,
    identity: (i32, i32),
) -> Result<Arc<dyn Dentry>, SysError> {
    if path.is_empty() {
        return Err(SysError::ENOENT);
    }
    let root = global_find_dentry("/")?;
    let mut dir = if path.starts_with('/') {
        root.clone()
    } else if dirfd == AtFlags::AT_FDCWD.bits() as isize {
        task.cwd()
    } else {
        task.with_fd_table(|table| table.get_file(dirfd as usize))?.dentry().ok_or(SysError::ENOTDIR)?
    };
    let mut pending: VecDeque<String> = path.split('/').filter(|part| !part.is_empty()).map(String::from).collect();
    if path.ends_with('/') {
        pending.push_back(String::from("."));
    }
    let mut links = 0;
    while let Some(component) = pending.pop_front() {
        let inode = dir.inode().ok_or(SysError::ENOENT)?;
        if inode.inode_type() != InodeMode::DIR {
            return Err(SysError::ENOTDIR);
        }
        check_mode(inode.as_ref(), identity, X_OK)?;
        match component.as_str() {
            "." => continue,
            ".." => {
                dir = dir.parent().unwrap_or_else(|| root.clone());
                continue;
            }
            _ => {}
        }
        if component.len() > 255 {
            return Err(SysError::ENAMETOOLONG);
        }
        let entry = dir.clone().walk(&component)?;
        if entry.is_negative() {
            return Err(SysError::ENOENT);
        }
        let inode = entry.inode().ok_or(SysError::ENOENT)?;
        if inode.inode_type() != InodeMode::LINK || (pending.is_empty() && no_follow) {
            dir = entry;
            continue;
        }
        links += 1;
        if links > 40 {
            return Err(SysError::ELOOP);
        }
        let target = inode.readlink()?;
        if target.is_empty() {
            return Err(SysError::ENOENT);
        }
        if target.starts_with('/') {
            dir = root.clone();
        }
        if target.ends_with('/') {
            pending.push_front(String::from("."));
        }
        for part in target.rsplit('/').filter(|part| !part.is_empty()) {
            pending.push_front(String::from(part));
        }
    }
    Ok(dir)
}

/// rename() renames a file, moving it between directories if
/// required.  Any other hard links to the file (as created using
/// link(2)) are unaffected.  Open file descriptors for oldpath are
/// also unaffected.
/// renameat2() has an additional flags argument.  A renameat2() call
/// with a zero flags argument is equivalent to renameat().
pub fn sys_renameat2(old_dirfd: isize, old_path: *const u8, new_dirfd: isize, new_path: *const u8, flags: i32) -> Result<isize, SysError> {
    let task = current_task().unwrap().clone();
    let flags = RenameFlags::from_bits(flags).ok_or(SysError::EINVAL)?;
    let _topology = MOUNT_TOPOLOGY.lock();

    let old_dentry = at_helper(task.clone(), old_dirfd, old_path, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    let new_dentry = at_helper(task.clone(), new_dirfd, new_path, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    if old_dentry.contains_mount() || new_dentry.contains_mount() {
        return Err(SysError::EBUSY);
    }


    let old_path = user_path_to_string(UserPtrRaw::new(old_path), &mut task.vm_space.lock())?;
    let new_path = user_path_to_string(UserPtrRaw::new(new_path), &mut task.vm_space.lock())?;
    log::debug!(" rename {} -> {}, using flags {:?}", old_path, new_path, flags);

    if flags.contains(RenameFlags::RENAME_EXCHANGE)
            && (flags.contains(RenameFlags::RENAME_NOREPLACE)
                || flags.contains(RenameFlags::RENAME_WHITEOUT))
    {
        return Err(SysError::EINVAL);
    }
    // the new dentry can not be the descendant of the old dentry
    let mut parent_opt = new_dentry.parent();
    while let Some(parent) = parent_opt {
        if Arc::ptr_eq(&parent, &old_dentry) {
            return Err(SysError::EINVAL);
        }
        parent_opt = parent.parent();
    }

    if new_dentry.state() == DentryState::NEGATIVE && flags.contains(RenameFlags::RENAME_EXCHANGE) {
        return Err(SysError::ENOENT);
    } else if flags.contains(RenameFlags::RENAME_NOREPLACE) && !new_dentry.is_negative() {
        return Err(SysError::EEXIST);
    }
    if old_dentry.is_negative() {
        return Err(SysError::ENOENT);
    }
    let old_inode = old_dentry.inode().ok_or(SysError::ENOENT)?;
    let parent = new_dentry.parent().ok_or(SysError::EBUSY)?;
    let directory = parent.inode().ok_or(SysError::ENOENT)?;
    old_inode.check_write_mount()?;
    directory.check_write_mount()?;
    check_same_filesystem(old_inode.as_ref(), directory.as_ref())?;
    let loop_inode = old_inode.downcast_ref::<Ext4Inode>().filter(|ext| ext.persistent_id().is_some());
    if old_inode.downcast_ref::<TmpInode>().is_some()
        || loop_inode.is_some()
        || old_inode.downcast_ref::<crate::fs::vfat::VfatInode>().is_some()
    {
        return rename_entry(&old_dentry, &new_dentry, &parent, flags, loop_inode);
    }
    dentry::invalidate_parent();
    let new_inode = new_dentry.inode();
    log::debug!("old inode size {}", old_inode.getattr().st_size);
    old_inode.rename(&new_dentry.path(), new_inode)?;
    new_dentry.set_inode(old_inode.clone());
    parent.add_child(new_dentry.clone());

    log::debug!("old dentry {}, old inode size {}; new dentry {}, new inode size {}", old_dentry.path(), old_inode.getattr().st_size, new_dentry.path(), new_dentry.inode().map(|i| i.getattr().st_size).unwrap_or(0));

    // warning: due to lwext4 unsupport for RENAME_EXCHANGE
    if flags.contains(RenameFlags::RENAME_EXCHANGE) {
        if let Some(inode) = new_dentry.inode() {
            old_dentry.set_inode(inode);
        }
    } else {
        old_dentry.clear_inode();
    }
    Ok(0)
}

fn rename_entry(
    old: &Arc<dyn Dentry>,
    new: &Arc<dyn Dentry>,
    destination: &Arc<dyn Dentry>,
    flags: RenameFlags,
    loop_inode: Option<&Ext4Inode>,
) -> SysResult {
    if flags.intersects(RenameFlags::RENAME_EXCHANGE | RenameFlags::RENAME_WHITEOUT) {
        return Err(SysError::EOPNOTSUPP);
    }
    let old_inode = old.inode().ok_or(SysError::ENOENT)?;
    let source = old.parent().ok_or(SysError::EBUSY)?;
    let old_backing = old.bind_backing().unwrap_or_else(|| old.clone());
    let dest_backing = destination.bind_backing().unwrap_or_else(|| destination.clone());
    let mut ancestor = Some(dest_backing.clone());
    while let Some(dir) = ancestor {
        if Arc::ptr_eq(&dir, &old_backing) {
            return Err(SysError::EINVAL);
        }
        ancestor = dir.parent();
    }
    if !new.is_negative() {
        let replacement = new.inode().ok_or(SysError::ENOENT)?;
        if Arc::ptr_eq(&replacement, &old_inode) {
            return Ok(0);
        }
        let old_dir = old_inode.inode_type().is_dir();
        let new_dir = replacement.inode_type().is_dir();
        if old_dir != new_dir {
            return Err(if old_dir { SysError::ENOTDIR } else { SysError::EISDIR });
        }
        if new_dir && new.has_active_children() {
            return Err(SysError::ENOTEMPTY);
        }
    }
    if let Some(ext) = loop_inode {
        if !new.is_negative() {
            return Err(SysError::EOPNOTSUPP);
        }
        let old_path = ext.path()?;
        let parent_inode = destination.inode().ok_or(SysError::ENOENT)?;
        let target = parent_inode.downcast_ref::<Ext4Inode>().ok_or(SysError::EXDEV)?.child_path(&new.name())?;
        ext.move_to(&target)?;
        let mut entries: Vec<_> = old_backing.children().into_values().collect();
        while let Some(entry) = entries.pop() {
            if let Some(inode) = entry.inode() {
                if let Some(ext) = inode.downcast_ref::<Ext4Inode>() {
                    ext.rebase(&old_path, &target);
                    entries.extend(entry.children().into_values());
                }
            }
        }
    } else if let Some(vfat) = old_inode.downcast_ref::<crate::fs::vfat::VfatInode>() {
        if !new.is_negative() {
            return Err(SysError::EOPNOTSUPP);
        }
        let parent_inode = destination.inode().ok_or(SysError::ENOENT)?;
        let directory = parent_inode.downcast_ref::<crate::fs::vfat::VfatInode>()
            .ok_or(SysError::EXDEV)?;
        vfat.move_to(directory, &new.name())?;
    }
    // Keep the source dentry alive so open files and cwd see the new path.
    let old_name = old.name();
    let new_name = new.name();
    prune_mount_cache(old);
    prune_mount_cache(new);
    if let Some(replaced) = new.inode() {
        new.clear_inode();
        notify_unlink(new, &replaced);
    }
    source.remove_child(&old_name);
    old_backing.relocate(&dest_backing, new_name.clone());
    if destination.bind_backing().is_some() {
        if old.bind_backing().is_some() {
            old.relocate(destination, new_name.clone());
            destination.add_child(old.clone());
        } else {
            // The destination alias discovers the newly attached backing entry.
            dest_backing.add_child(old_backing);
        }
    } else {
        destination.add_child(old_backing);
    }
    fanotify::moved(old, &old_inode, &(old_name, source), &(new_name, destination.clone()));
    Ok(0)
}

/// syscall: ftruncate
pub fn sys_fallocate(fd: usize, mode: u32, offset: usize, length: usize) -> SysResult {
    if (offset as isize) < 0 || (length as isize) <= 0 {
        return Err(SysError::EINVAL);
    }
    if offset.checked_add(length).is_none_or(|end| end > isize::MAX as usize) {
        return Err(SysError::EFBIG);
    }
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_writable_file(fd))?;
    let inode = file.inode()?;
    let tmp = inode.downcast_ref::<TmpInode>().ok_or(SysError::EOPNOTSUPP)?;
    tmp.allocate_range(mode, offset, length)?;
    Ok(0)
}

pub fn sys_ftruncate(fildes: usize, length: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    if (length as isize) < 0 {
        return Err(SysError::EINVAL)
    }
    log::debug!("[sys_ftruncate] fd {} truncate size to {}", fildes, length);
    let file = task.with_fd_table(|f| f.get_file(fildes))?;
    if !file.writable() {
        return Err(SysError::EINVAL);
    }
    file.inode()?.truncate(length)?;
    fanotify::emit(&file, fanotify::MODIFY);
    Ok(0)
}

pub fn sys_truncate(pathname: *const u8, length: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let path = user_path_to_string(
        UserPtrRaw::new(pathname),
        &mut task.get_vm_space().lock()
    )?;
    if path == "" {
        return Err(SysError::ENOENT);
    }
    let dentry = at_helper1(task, -100, &path, AtFlags::empty())?;
    log::info!("[sys_truncate] {}({}) truncate size to {}", path, dentry.path(), length);
    if (length as isize) < 0 {
        return Err(SysError::E2BIG)
    }
    let inode = dentry.inode().ok_or(SysError::EINVAL)?;
    inode.inode_type().is_dir_err()?;
    inode.truncate(length)?;
    Ok(0)
}


/// Flush supported regular files/directories, propagating invalid FD and I/O errors.
pub fn sys_fsync(fd: usize) -> SysResult {
    let task = current_task().unwrap();
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let inode = file.inode()?;
    let kind = inode.inode_type();
    if kind != InodeMode::FILE && kind != InodeMode::DIR {
        return Err(SysError::EINVAL);
    }
    inode.sync()?;
    Ok(0)
}

pub fn sys_fdatasync(fd: usize) -> SysResult {
    // Flushing metadata as well is a conservative superset of fdatasync.
    sys_fsync(fd)
}

/// readahead: readahead() initiates readahead on a file so that subsequent reads
// from that file will be satisfied from the cache
pub fn sys_readahead(fd: usize, _offset: usize, _count: usize) -> SysResult {
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_readable_file(fd))?;
    let inode = file.inode().map_err(|_| SysError::EINVAL)?;
    if inode.inode_type() != InodeMode::FILE || inode.cache().is_none() {
        return Err(SysError::EINVAL);
    }
    Ok(0)
}


/// at helper:
/// since many "xxxat" type file system syscalls will use the same logic of getting dentry,
/// we need to write a helper function to reduce code duplication
/// warning: for supporting more "at" syscall, emptry path is allowed here,
/// caller should check the path before calling at_helper if it doesnt expect empty path
pub fn at_helper(task: Arc<TaskControlBlock>, dirfd: isize, pathname: *const u8, flags: AtFlags) -> Result<Arc<dyn Dentry>, SysError> {
    if pathname.is_null() && !flags.contains(AtFlags::AT_EMPTY_PATH) {
        return Err(SysError::EFAULT);
    }
    let mut storage = PathBuffer([0; 64]);
    let path = user_path_to_stack(&mut storage,
            UserPtrRaw::new(pathname), 
            &mut task.get_vm_space().lock()
    )?;
    at_helper1(task, dirfd, path.as_str(), flags)
}

pub fn at_helper1(task: Arc<TaskControlBlock>, dirfd: isize, path: &str, flags: AtFlags) -> Result<Arc<dyn Dentry>, SysError> {
    lookup_path(&task, dirfd, path, flags)
}

#[inline]
fn has_parent_component(path: &str) -> bool {
    path.as_bytes().contains(&b'.') && path.split('/').any(|part| part == "..")
}

fn lookup_path(task: &TaskControlBlock, dirfd: isize, path: &str, flags: AtFlags) -> Result<Arc<dyn Dentry>, SysError> {
    let dentry = if path != "" {
        if path.starts_with("/") {
            // walk already skips empty components and ".".
            if has_parent_component(path) {
                global_find_dentry(&rel_path_to_abs(path, "").ok_or(SysError::ENOENT)?)?
            } else {
                global_find_dentry(path)?
            }
        } else {
            // getting full path (absolute path)
            let mut rel_path = path;
            let mut parent_dentry = if dirfd as i32 == AtFlags::AT_FDCWD.bits() {
                // look up in the current dentry
                task.with_cwd(|d| d.clone())
            } else {
                // look up in the current task's fd table
                // which the inode fd points to should be a dir
                let dir = task.with_fd_table(|t| t.get_file(dirfd as usize))?;
                dir.dentry().ok_or(SysError::ENOTDIR)?
            };
            if parent_dentry.is_negative() {
                return Err(SysError::ENOENT)
            }

            // resolve ../ to get final parent
            // Symbolic links may contain ..  path components, which (if used at
            // the start of the link) refer to the parent directories of that in
            // which the link resides.
            let mut cnt = 0usize;
            while rel_path.starts_with("../") {
                log::debug!("before resolve parent {}, rel_path {}", parent_dentry.path(), rel_path);
                if cnt > 0 {
                    if let Some(p) = parent_dentry.parent() {
                        parent_dentry = p;
                    }
                }
                rel_path = rel_path.trim_start_matches("..");
                rel_path = rel_path.trim_start_matches("/");
                cnt += 1;
                if cnt >= 40 {
                    warn!("should not have so many ../, may occur some error");
                    return Err(SysError::ELOOP);
                }
                log::debug!("finish resolve parent {}, rel_path {}", parent_dentry.path(), rel_path);
            }

            if !has_parent_component(rel_path) {
                parent_dentry.mounted_view().walk(rel_path)?
            } else {
                let fpath = rel_path_to_abs(&parent_dentry.path(), &rel_path).ok_or(SysError::ENOENT)?;
                log::debug!("ffpath: {}", fpath);
                global_find_dentry(&fpath)?
            }
        }
    } else {
        if !flags.contains(AtFlags::AT_EMPTY_PATH) {
            return Err(SysError::ENOENT);
        }
        if dirfd as i32 == AtFlags::AT_FDCWD.bits() {
            task.with_cwd(|d| d.clone())
        } else {
            let file = task.with_fd_table(|t| t.get_file(dirfd as usize))?;
            file.dentry().ok_or(SysError::EBADF)?
        }
    };

    if flags.contains(AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(dentry)
    } else {
        dentry.follow()
    }
}


/// umask() sets the calling process's file mode creation mask (umask) to
/// mask & 0777 
pub fn sys_umask(mask: i32) -> SysResult {
    let task = current_task().unwrap();
    let previous = core::mem::replace(&mut *task.fs.umask.lock(), mask as u32 & 0o777);
    Ok(previous as isize)
}

fn creation_attrs<I: crate::fs::vfs::Inode + ?Sized>(
    task: &TaskControlBlock,
    requested: u32,
    kind: InodeMode,
    parent: &I,
) -> (InodeMode, u32) {
    let mut mode = kind | InodeMode::from_bits_truncate(requested & 0o7777 & !*task.fs.umask.lock());
    let mut gid = task.egid() as u32;
    if parent.inode_inner().mode().contains(InodeMode::SET_GID) {
        gid = parent.inode_inner().gid();
        if kind == InodeMode::DIR {
            mode.insert(InodeMode::SET_GID);
        }
    }
    if kind != InodeMode::DIR && task.euid() != 0 && gid != task.egid() as u32 {
        mode.remove(InodeMode::SET_GID);
    }
    (mode, gid)
}

pub fn sys_fadvise(fd: usize, _offset: usize, _len: usize, advice: i32) -> SysResult {
    let task = current_task().unwrap();
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let inode = file.inode()?;
    match advice {
        0..=5 => {}
        _ => return Err(SysError::EINVAL) 
    }
    if inode.inode_type() == InodeMode::FIFO {
        return Err(SysError::ESPIPE);
    }
    Ok(0)
}
