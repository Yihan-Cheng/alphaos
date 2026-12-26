//! Trap handling functionality
//!
//! For rCore, we have a single trap entry point, namely `__alltraps`. At
//! initialization in [`init()`], we set the `stvec` CSR to point to it.
//!
//! All traps go through `__alltraps`, which is defined in `trap.S`. The
//! assembly language code does just enough work restore the kernel space
//! context, ensuring that Rust code safely runs, and transfers control to
//! [`trap_handler()`].
//!
//! It then calls different functionality based on what exactly the exception
//! was. For example, timer interrupts trigger task preemption, and syscalls go
//! to [`syscall()`].

use alloc::sync::Arc;
use downcast_rs::Downcast;
use hal::constant::{Constant, ConstantsHal};
use hal::instruction::{self, Instruction, InstructionHal};
use hal::pagetable::PageTableHal;
use hal::println;
use hal::trap::{set_kernel_trap_entry, set_user_trap_entry, TrapContext, TrapContextHal, TrapType, TrapTypeHal};
use hal::util::backtrace;
use crate::fs::procfs::interrupt::IRQ_COUNTER;
use crate::mm::vm::{KernVmSpaceHal, PageFaultAccessType, UserVmSpaceHal};
use crate::mm::KVMSPACE;
use crate::signal::{SigInfo, SIGILL, SIGKILL, SIGSEGV, SIGTRAP};
use crate::utils::timer::TimerGuard;
use hal::addr::VirtAddr;
use crate::syscall::SyscallId::{SYSCALL_CLOCK_NANOSLEEP, SYSCALL_GETPRIORITY, SYSCALL_MSGRCV, SYSCALL_MSGSND, SYSCALL_NANOSLEEP};
use crate::utils::async_utils::yield_now;
use crate::executor;
use crate::processor::context::SumGuard;
use crate::syscall::{syscall, SysError};
use crate::task::task::TaskControlBlock;
use crate::task::{
     current_user_token, current_task,
};
use crate::processor::processor::{current_processor, current_trap_cx};
use crate::timer::set_next_trigger;
use core::arch::{asm, global_asm};
use alloc::{format, task};
use log::{info, warn};
use core::sync::atomic::Ordering;

hal::define_user_trap_handler!(user_trap_handler);

// Keep parked stream and syscall payloads word aligned, including
// across the async state machine's match on the trap kind.
#[repr(usize)]
pub(crate) enum PendingTrap {
    // Completed synchronously. Only the current uninterrupted UP slice
    // can use this hint, after the ordinary signal and scheduling checks.
    Identity,
    Syscall(crate::syscall::SyscallId),
    Stream(crate::syscall::StreamIo),
    // Short reads can park directly in the scheduler's typed slot. Do
    // not build and then unpack an entire stream continuation to do so.
    #[cfg(not(feature = "smp"))]
    Pipe(Arc<crate::fs::pipefs::PipeFile>, crate::mm::UserSliceRaw<u8>),
    #[cfg(not(feature = "smp"))]
    Futex(crate::syscall::futex::FutexHashKey),
    Interrupted,
    #[cfg(not(feature = "smp"))]
    Delivered,
    Other(TrapType),
}

#[inline(never)]
fn resolve_user_fault(task: &Arc<TaskControlBlock>, addr: usize, access: PageFaultAccessType) {
    if task.with_mut_vm_space(|vm| vm.handle_page_fault(VirtAddr::from(addr), access)).is_err() {
        log::debug!("unhandled user fault pid={} tid={} addr={addr:#x} access={access:?} epc={:#x}",
            task.pid(), task.tid(), *task.get_trap_cx().sepc());
        task.recv_sigs(SigInfo { si_signo: SIGSEGV, si_code: SigInfo::KERNEL, si_pid: None });
    }
}

// Keep the numbers tied to the ABI enum. Matching the integer once
// lets the compiler generate a jump table without constructing a
// SyscallId for the common path. Unknown numbers still go to from_repr.
mod fast_nr {
    macro_rules! numbers {
        ($($name:ident),+ $(,)?) => {
            $(pub(super) const $name: usize = crate::syscall::SyscallId::$name as usize;)+
        };
    }
    numbers! {
        SYSCALL_READ, SYSCALL_WRITE, SYSCALL_LSEEK, SYSCALL_GETPID, SYSCALL_GETPPID,
        SYSCALL_OPENAT, SYSCALL_CLOSE, SYSCALL_UNLINKAT, SYSCALL_FSTAT, SYSCALL_FSTATAT,
        SYSCALL_EXIT, SYSCALL_EXIT_GROUP, SYSCALL_CLONE, SYSCALL_FUTEX, SYSCALL_SET_ROBUST_LIST,
        SYSCALL_BRK, SYSCALL_MADVISE, SYSCALL_MMAP, SYSCALL_MUNMAP, SYSCALL_MPROTECT,
        SYSCALL_CLOCK_GETTIME, SYSCALL_GETTIMEOFDAY, SYSCALL_RT_SIGACTION, SYSCALL_KILL,
        SYSCALL_RT_SIGPROCMASK, SYSCALL_RT_SIGRETURN, SYSCALL_PPOLL, SYSCALL_PSELECT6,
        SYSCALL_SENDTO, SYSCALL_RECVFROM, SYSCALL_READV, SYSCALL_WRITEV,
        SYSCALL_PREAD, SYSCALL_PWRITE, SYSCALL_PREADV, SYSCALL_PWRITEV, SYSCALL_PREADV2, SYSCALL_PWRITEV2,
    }
}

/// Synchronous traps return to the scheduler without constructing or
/// polling the asynchronous I/O dispatcher. Decode and advance the PC once.
#[inline(always)]
pub(crate) fn enter_user_trap(task: &Arc<TaskControlBlock>, a0: usize) -> Option<PendingTrap> {
    set_kernel_trap_entry();
    #[cfg(not(feature = "smp"))]
    {
        let hint = &mut task.get_trap_cx().repeat;
        // Always normalize the one-entry UP descriptor before *any*
        // observer, including signal/IRQ processing or another syscall.
        if hint.kind == hal::trap::Repeat::TMP_OPEN {
            crate::syscall::fs::publish_tmp(task, hint);
        }
        hint.kind = 0;
    }
    let trap_type = TrapType::get();
    #[cfg(not(feature = "smp"))]
    if trap_type == TrapType::Timer {
        if crate::timer::sample_user(task) {
            unsafe { Instruction::enable_interrupt() };
            return None;
        }
    } else {
        crate::timer::end_burst();
    }
    unsafe { Instruction::enable_interrupt() };
    if !matches!(trap_type, TrapType::Syscall) {
        // Fault handling cannot suspend. Stay in the current trap frame
        // and use the common return path for signals and preemption.
        let (addr, access) = match trap_type {
            TrapType::StorePageFault(addr) => (addr, PageFaultAccessType::WRITE),
            TrapType::LoadPageFault(addr) => (addr, PageFaultAccessType::READ),
            TrapType::InstructionPageFault(addr) => (addr, PageFaultAccessType::EXECUTE),
            _ => return Some(PendingTrap::Other(trap_type)),
        };
        #[cfg(not(feature="smp"))]
        if access==PageFaultAccessType::WRITE && addr&4095==0
            && !task.is_fifo() && !task.signal_work.load(Ordering::Acquire)
            && Arc::strong_count(task.get_vm_space())==1 && !crate::executor::has_runnable_task()
            && task.get_vm_space().lock().try_fill(task.get_trap_cx(),Some(addr))
        {
            return None;
        }
        resolve_user_fault(task, addr, access);
        #[cfg(not(feature="smp"))]
        if access==PageFaultAccessType::WRITE && addr&4095 < 64 {
            crate::timer::note_fault(addr);
        }
        return None;
    }
    let cx = task.get_trap_cx();
    let syscall_id = cx.syscall_id();
    *cx.sepc() += 4;
    use fast_nr as nr;
    use crate::syscall::{self as sc, SyscallId::*};
    use core::ops::ControlFlow;
    let _sum = SumGuard::new();
    let result = match syscall_id {
        nr::SYSCALL_READ | nr::SYSCALL_WRITE => {
            let write = syscall_id == nr::SYSCALL_WRITE;
            let ptr = cx.syscall_arg_nth(1);
            let len = cx.syscall_arg_nth(2);
            #[cfg(not(feature = "smp"))]
            if let Some(result) = sc::fs::small_pipe(task, a0, ptr, len, write) {
                match result {
                    ControlFlow::Continue((file, raw)) => return Some(PendingTrap::Pipe(file, raw)),
                    ControlFlow::Break(n) => {
                        task.get_trap_cx().set_ret_nth(0, n as usize);
                        return (n == -SysError::EINTR.code()).then_some(PendingTrap::Interrupted);
                    }
                }
            }
            let value = match sc::start_stream(task, a0, ptr, len, write) {
                Ok(ControlFlow::Continue(op)) => return Some(PendingTrap::Stream(op)),
                Ok(ControlFlow::Break(n)) => n,
                Err(e) => -e.code(),
            };
            task.get_trap_cx().set_ret_nth(0, value as usize);
            return (value == -SysError::EINTR.code()).then_some(PendingTrap::Interrupted);
        }
        nr::SYSCALL_LSEEK => sc::fs::seek_from(task, a0, cx.syscall_arg_nth(1) as isize, cx.syscall_arg_nth(2)),
        nr::SYSCALL_GETPID => {
            cx.set_ret_nth(0, task.pid());
            return Some(PendingTrap::Identity);
        }
        nr::SYSCALL_GETPPID => {
            match sc::sys_getppid() {
                Ok(pid) => {
                    cx.set_ret_nth(0, pid as usize);
                    return Some(PendingTrap::Identity);
                }
                Err(err) => Err(err),
            }
        }
        nr::SYSCALL_OPENAT => sc::fs::open_from(task, a0 as isize, cx.syscall_arg_nth(1) as *const u8, cx.syscall_arg_nth(2) as i32, cx.syscall_arg_nth(3) as u32),
        nr::SYSCALL_UNLINKAT => sc::fs::unlink_from(task, a0 as isize, cx.syscall_arg_nth(1) as *const u8, cx.syscall_arg_nth(2) as i32),
        nr::SYSCALL_CLOSE => sc::fs::close_from(task, a0),
        nr::SYSCALL_FSTAT => sc::fs::fstat_from(task, a0, cx.syscall_arg_nth(1)),
        nr::SYSCALL_FSTATAT => sc::sys_fstatat(a0 as isize, cx.syscall_arg_nth(1) as *const u8, cx.syscall_arg_nth(2), cx.syscall_arg_nth(3) as i32),
        // Thread creation and teardown are synchronous. Keep vfork
        // and timed futex operations in their original futures.
        nr::SYSCALL_EXIT => sc::sys_exit(a0 as i32),
        nr::SYSCALL_EXIT_GROUP => sc::sys_exit_group(a0 as i32),
        nr::SYSCALL_CLONE if a0 as u64 & sc::CloneFlags::VFORK.bits() == 0 => sc::sys_clone_sync(
            a0 as u64, cx.syscall_arg_nth(1).into(), VirtAddr(cx.syscall_arg_nth(2)),
            VirtAddr(cx.syscall_arg_nth(3)), VirtAddr(cx.syscall_arg_nth(4))),
        nr::SYSCALL_SET_ROBUST_LIST => sc::futex::sys_set_robust_list(a0 as _, cx.syscall_arg_nth(1)),
        #[cfg(not(feature = "smp"))]
        nr::SYSCALL_FUTEX if sc::futex::is_untimed_wait(cx.syscall_arg_nth(1) as i32, cx.syscall_arg_nth(3)) => {
            match sc::futex::start_wait(task, a0, cx.syscall_arg_nth(1) as i32,
                cx.syscall_arg_nth(2) as u32, cx.syscall_arg_nth(5) as u32)
            {
                Ok(key) => return Some(PendingTrap::Futex(key)),
                Err(err) => Err(err),
            }
        }
        nr::SYSCALL_FUTEX => match sc::futex::try_fast(a0, cx.syscall_arg_nth(1) as i32,
            cx.syscall_arg_nth(2) as u32, cx.syscall_arg_nth(3)) {
            Some(result) => result,
            None => return Some(PendingTrap::Syscall(SYSCALL_FUTEX)),
        },
        nr::SYSCALL_BRK => sc::brk_from(task, VirtAddr::from(a0)),
        nr::SYSCALL_MADVISE => sc::mm::sys_madvise(VirtAddr::from(a0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2) as i32),
        nr::SYSCALL_MUNMAP => sc::mm::sys_munmap(VirtAddr::from(a0), cx.syscall_arg_nth(1)),
        nr::SYSCALL_MPROTECT => sc::mm::sys_mprotect(VirtAddr::from(a0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2) as i32),
        nr::SYSCALL_MMAP => sc::mm::sys_mmap(VirtAddr::from(a0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2) as i32, cx.syscall_arg_nth(3) as i32,
            cx.syscall_arg_nth(4), cx.syscall_arg_nth(5)),
        nr::SYSCALL_CLOCK_GETTIME => sc::sys_clock_gettime(a0, cx.syscall_arg_nth(1)),
        nr::SYSCALL_GETTIMEOFDAY => sc::sys_gettimeofday(a0),
        nr::SYSCALL_KILL => {
            let sig = cx.syscall_arg_nth(1) as i32;
            #[cfg(not(feature = "smp"))]
            if sig != 0 && task.deliver_self(a0 as isize, sig) {
                // Both the handler arguments and the return value in the
                // saved frame have already been installed.
                return None;
            }
            sc::kill_from(task, a0 as isize, sig)
        }
        nr::SYSCALL_RT_SIGACTION => sc::rt_sigaction_from(task, a0 as i32, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3)),
        nr::SYSCALL_RT_SIGPROCMASK => sc::rt_sigprocmask_from(task, a0 as i32, cx.syscall_arg_nth(1) as *const _, cx.syscall_arg_nth(2) as *mut _, cx.syscall_arg_nth(3)),
        nr::SYSCALL_RT_SIGRETURN => sc::rt_sigreturn_from(task),
        #[cfg(not(feature = "smp"))]
        nr::SYSCALL_PPOLL => match sc::io::try_poll_ready(a0, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3)) {
            Some(res) => res,
            None => return Some(PendingTrap::Syscall(SYSCALL_PPOLL)),
        },
        nr::SYSCALL_PSELECT6 => match sc::io::try_sync_pselect6(a0 as i32, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3),
            cx.syscall_arg_nth(4), cx.syscall_arg_nth(5)) {
            Some(res) => res,
            None => return Some(PendingTrap::Syscall(SYSCALL_PSELECT6)),
        },
        // Offset occupies arguments 3 and 4 in the v2 ABI, with flags
        // in argument 5. On a 64-bit target the low word holds all bits.
        // A single vector may itself refer to the target cache page.
        #[cfg(not(feature = "smp"))]
        nr::SYSCALL_PREADV2 | nr::SYSCALL_PWRITEV2
            if cx.syscall_arg_nth(2) == 1 && (cx.syscall_arg_nth(3) as isize) >= 0
            && (cx.syscall_arg_nth(5) == 0 || (syscall_id == nr::SYSCALL_PWRITEV2
                && cx.syscall_arg_nth(5) == crate::fs::RwfFlags::RWF_NOAPPEND.bits() as usize)) =>
        {
            let (iov, off) = (cx.syscall_arg_nth(1), cx.syscall_arg_nth(3));
            let (id, ret) = if syscall_id == nr::SYSCALL_PWRITEV2 {
                (SYSCALL_PWRITEV2, sc::fs::positioned_ext4::<true, true>(task, a0, iov, 1, off))
            } else {
                (SYSCALL_PREADV2, sc::fs::positioned_ext4::<false, true>(task, a0, iov, 1, off))
            };
            match ret {
                Some(result) => result,
                None => return Some(PendingTrap::Syscall(id)),
            }
        }
        nr::SYSCALL_READV..=nr::SYSCALL_PWRITEV => {
            let (id, ret) = match syscall_id {
                nr::SYSCALL_READV => (SYSCALL_READV, sc::try_sync_readv(a0, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2))),
                nr::SYSCALL_WRITEV => (SYSCALL_WRITEV, sc::try_sync_writev(a0, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2))),
                nr::SYSCALL_PREAD => (SYSCALL_PREAD, sc::try_sync_pread(a0, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3))),
                nr::SYSCALL_PWRITE => (SYSCALL_PWRITE, sc::try_sync_pwrite(a0, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3))),
                nr::SYSCALL_PREADV => (SYSCALL_PREADV, sc::try_sync_preadv(a0, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3))),
                _ => (SYSCALL_PWRITEV, sc::try_sync_pwritev(a0, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3))),
            };
            let Some(ret) = ret else { return Some(PendingTrap::Syscall(id)); };
            let value = ret.unwrap_or_else(|e| -e.code());
            task.get_trap_cx().set_ret_nth(0, value as usize);
            return (value == -SysError::EINTR.code()).then_some(PendingTrap::Interrupted);
        }
        // Named IPv4 UDP sends already know their syscall number.
        // Avoid general enum decoding on the local success path.
        #[cfg(not(feature = "smp"))]
        nr::SYSCALL_SENDTO if cx.syscall_arg_nth(4) != 0 && matches!(cx.syscall_arg_nth(3), 0 | 0x4000) => {
            let len = cx.syscall_arg_nth(2);
            match sc::net::try_local_datagram(task, a0, cx.syscall_arg_nth(1), len,
                cx.syscall_arg_nth(4), cx.syscall_arg_nth(5)) {
                Some(true) => return Some(PendingTrap::Stream(sc::StreamIo::Sent(len))),
                Some(false) => Ok(len as isize),
                None => return dispatch_other(task, syscall_id),
            }
        }
        #[cfg(not(feature = "smp"))]
        nr::SYSCALL_SENDTO | nr::SYSCALL_RECVFROM if (cx.syscall_arg_nth(4) == 0 || syscall_id == nr::SYSCALL_RECVFROM)
            && (cx.syscall_arg_nth(3) == 0 || syscall_id == nr::SYSCALL_SENDTO && cx.syscall_arg_nth(3) == 0x4000) =>
        {
            let send = syscall_id == nr::SYSCALL_SENDTO;
            match sc::net::local_socket_io(task, a0, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2),
                send, cx.syscall_arg_nth(4), cx.syscall_arg_nth(5)) {
                Some(ControlFlow::Continue(op)) => return Some(PendingTrap::Stream(op)),
                Some(ControlFlow::Break(result)) => result,
                None => return dispatch_other(task, syscall_id),
            }
        }
        _ => return dispatch_other(task, syscall_id),
    };
    #[cfg(not(feature = "smp"))]
    if matches!(syscall_id, nr::SYSCALL_SENDTO | nr::SYSCALL_RECVFROM)
        // Short replies frequently have a waiting peer and the next
        // operation often has to sleep. Keep them on the normal path.
        && matches!(result, Ok(n) if n > 64 && n <= crate::config::PAGE_SIZE as isize)
    {
        let hint = &mut task.get_trap_cx().repeat;
        hint.kind = hal::trap::Repeat::LOCAL_IO;
        // An IRQ, a different trap or a scheduling point ends the
        // lifetime of both same-direction VM checks.
        hint.data[0] = 0;
        hint.data[4] = 0; // no TCP or UDP socket borrow survives a full trap
        hint.data[6] = 0; // UDP input address
        hint.data[8] = 0; // UDP output address and socklen pair
        hint.data[2] = 0;
    }
    // sigreturn may have replaced the entire frame, including a0.
    task.get_trap_cx().set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
    None
}

#[inline(never)]
fn dispatch_other(task: &Arc<TaskControlBlock>, syscall_id: usize)
    -> Option<PendingTrap>
{
    use crate::syscall::SyscallId::*;
    let cx = task.get_trap_cx();
    let Some(id) = crate::syscall::SyscallId::from_repr(syscall_id) else {
        log::warn!("Syscall number not included: {syscall_id}");
        cx.set_ret_nth(0, (-SysError::ENOSYS.code()) as usize);
        return None;
    };
    if let Some(result) = crate::syscall::identity_call(id) {
        let success = result.is_ok();
        cx.set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
        return success.then_some(PendingTrap::Identity);
    }
    let _sum = SumGuard::new();
    #[cfg(not(feature = "smp"))]
    if id == SYSCALL_SENDTO && cx.syscall_arg_nth(4) == 0 && matches!(cx.syscall_arg_nth(3), 0 | 0x4000) {
        let [fd, buf, len, _, addr, alen] = core::array::from_fn(|i| cx.syscall_arg_nth(i));
        if let Some(must_yield) = crate::syscall::net::try_local_datagram(task, fd, buf, len, addr, alen) {
            if must_yield {
                return Some(PendingTrap::Stream(crate::syscall::StreamIo::Sent(len)));
            }
            cx.set_ret_nth(0, len);
            return None;
        }
    }
    if !matches!(id, SYSCALL_CLOCK_NANOSLEEP | SYSCALL_NANOSLEEP) {
        if let Some(result) = crate::syscall::sync_syscall(id, cx) {
            task.get_trap_cx()
                .set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
            return None;
        }
    }
    Some(PendingTrap::Syscall(id))
}

pub async fn user_trap_handler() -> bool {
    let task = current_task().unwrap();
    let a0 = task.get_trap_cx().ret_nth(0);
    match enter_user_trap(task, a0) {
        None => false,
        Some(work) => handle_pending_trap(work).await,
    }
}

#[inline(always)]
pub(crate) async fn handle_pending_trap(work: PendingTrap) -> bool {
    let trap_type = match work {
        PendingTrap::Identity => return false,
        PendingTrap::Interrupted => return true,
        #[cfg(not(feature = "smp"))]
        PendingTrap::Delivered => return false,
        #[cfg(not(feature = "smp"))]
        PendingTrap::Pipe(file, raw) => {
            let result = crate::syscall::StreamIo::PipeRead(file, raw).resume().await
                .unwrap_or_else(|err| -err.code());
            current_task().unwrap().get_trap_cx().set_ret_nth(0, result as usize);
            return result == -SysError::EINTR.code();
        }
        #[cfg(not(feature = "smp"))]
        PendingTrap::Futex(key) => {
            // The standalone user_trap_handler has no scheduler slice.
            crate::utils::suspend_now().await;
            let task = current_task().unwrap();
            let result = crate::syscall::futex::finish_wait(task, key)
                .unwrap_or_else(|err| -err.code());
            task.get_trap_cx().set_ret_nth(0, result as usize);
            return result == -SysError::EINTR.code();
        }
        PendingTrap::Stream(op) => {
            let result = op.resume().await.unwrap_or_else(|err| -err.code());
            current_task().unwrap().get_trap_cx().set_ret_nth(0, result as usize);
            return result == -SysError::EINTR.code();
        }
        PendingTrap::Syscall(id) => {
            use crate::syscall::{SyscallId::*, sys_pread, sys_pwrite};
            let syscall_id = id as usize;
            let _sum = SumGuard::new();
            let cx = current_task().unwrap().get_trap_cx();
            // Keep stream I/O out of the large general dispatch future.
            // Both paths still use the same EINTR and signal handling below.
            let result = match id {
                SYSCALL_CLOCK_NANOSLEEP => {
                    let [clock, flags, req, rem] = core::array::from_fn(|i| cx.syscall_arg_nth(i));
                    crate::syscall::sys_clock_nanosleep(clock, flags, req, rem).await
                        .unwrap_or_else(|err| -err.code())
                }
                SYSCALL_NANOSLEEP => {
                    let [req, rem] = core::array::from_fn(|i| cx.syscall_arg_nth(i));
                    crate::syscall::sys_nanosleep(req, rem).await.unwrap_or_else(|err| -err.code())
                }
                SYSCALL_SENDTO | SYSCALL_RECVFROM => {
                    use crate::syscall::net::{sys_recvfrom, sys_sendto};
                    let [fd, buf, len, flags, addr, addrlen] = core::array::from_fn(|i| cx.syscall_arg_nth(i));
                    let ret = if id == SYSCALL_SENDTO {
                        sys_sendto(fd, buf, len, flags, addr, addrlen).await
                    } else {
                        sys_recvfrom(fd, buf, len, flags, addr, addrlen).await
                    };
                    ret.unwrap_or_else(|err| -err.code())
                }
                SYSCALL_PREAD | SYSCALL_PWRITE => {
                    let [fd, buf, count, offset] = core::array::from_fn(|i| cx.syscall_arg_nth(i));
                    let ret = if id == SYSCALL_PREAD {
                        sys_pread(fd, buf, count, offset).await
                    } else {
                        sys_pwrite(fd, buf, count, offset).await
                    };
                    ret.unwrap_or_else(|err| -err.code())
                }
                _ => syscall(id, core::array::from_fn(|i| cx.syscall_arg_nth(i))).await,
            };
            current_task().unwrap().get_trap_cx().set_ret_nth(0, result as usize);

            // Sleep and SysV send/receive return EINTR even with SA_RESTART.
            if result == -(SysError::EINTR as isize)
                && syscall_id != SYSCALL_GETPRIORITY as usize
                && syscall_id != SYSCALL_CLOCK_NANOSLEEP as usize
                && syscall_id != SYSCALL_NANOSLEEP as usize
                && syscall_id != SYSCALL_MSGSND as usize
                && syscall_id != SYSCALL_MSGRCV as usize
            {
                log::debug!("[user_trap_handler] syscall {syscall_id} interrupted");
                return true;
            }
            return false;
        }
        PendingTrap::Other(trap) => trap,
    };
    match trap_type {
        TrapType::Breakpoint => {
            let task = current_task().unwrap();
            log::warn!(
                "[user_trap_handler] task {} break point",
                task.tid()
            );
            let task = current_task().unwrap().clone();
            // task.set_stopped();
            task.recv_sigs(SigInfo { si_signo: SIGTRAP, si_code: SigInfo::KERNEL, si_pid: None });
        }
        TrapType::IllegalInstruction(_) => {
            println!("[trap_handler] IllegalInstruction in application, kernel killed it.");
            // illegal instruction exit code
            let task = current_task().unwrap();
            task.recv_sigs(SigInfo { si_signo: SIGILL, si_code: SigInfo::KERNEL, si_pid: None });
        }
        TrapType::Timer => {
            IRQ_COUNTER.lock().add_timer_irq_cnt();
            crate::timer::timer::TIMER_MANAGER.check();
            #[cfg(feature = "smp")]
            crate::processor::processor::current_processor().update_load_avg();
            set_next_trigger();
            // FIFO threads run until they block, yield, or a higher-priority thread preempts them.
            // The latter is checked at the common userspace return point.
            // Only yield on timer tick when another runnable task is actually waiting.
            // Avoids redundant context switch + TLB flush during single-task CPU workloads.
            if !current_task().unwrap().is_fifo() && crate::executor::has_runnable_task() {
                yield_now().await;
            }
        }
        TrapType::ExternalInterrupt => {
            // println!("ExternalInterrupt");
            let manager = crate::devices::DEVICE_MANAGER.lock();
            manager.handle_irq();
        }
        TrapType::Processed => {}
        trap => {
            panic!(
                "[trap_handler] Unsupported trap! {:?}", trap
            );
        }
    }
    false
    // println!("before trap_return");
}

/// Preserve the current task and trap frame across the assembly round trip.
#[inline(always)]
pub fn trap_return(task: &TaskControlBlock, repeat_identity: bool, allow_checked: bool) -> usize {
    unsafe {
        Instruction::disable_interrupt();  
    }
    // No task switch can change the parent or credentials in this
    // uniprocessor slice. Check deferred work again with IRQs masked.
    // Interrupts and faults always use the complete saved context.
    #[cfg(not(feature = "smp"))]
    {
        use hal::trap::Repeat;
        let cx = task.get_trap_cx();
        let hint = &cx.repeat;
        // A helper reused from another syscall must not arm a shortcut
        // whose register layout differs from the original request.
        let checked = allow_checked && !matches!(hint.kind, 0 | Repeat::FILE_IO)
            && cx.syscall_id() == match hint.kind {
            Repeat::ZERO => fast_nr::SYSCALL_READ,
            Repeat::DISCARD => fast_nr::SYSCALL_WRITE,
            Repeat::ATTR => fast_nr::SYSCALL_FSTATAT,
            Repeat::DIRECT_ATTR => fast_nr::SYSCALL_FSTAT,
            Repeat::EXTENDED_ATTR => crate::syscall::SyscallId::SYSCALL_STATX as usize,
            Repeat::ACTION => fast_nr::SYSCALL_RT_SIGACTION,
            Repeat::READY_SET => fast_nr::SYSCALL_PSELECT6,
            _ => usize::MAX,
        }
            && (hint.kind != hal::trap::Repeat::ZERO
                || hint.data[0] == crate::timer::get_coarse_time_ticks());
        // A regular file stream can alternate absolute seeks and short
        // reads/writes. Each hit checks the current fd, VM and cache anew.
        let resident = allow_checked && match hint.kind {
            Repeat::HEAP_GROW => cx.syscall_id() == fast_nr::SYSCALL_BRK,
            Repeat::TMP_IOV => cx.syscall_id() == fast_nr::SYSCALL_WRITEV,
            Repeat::LOCAL_IO => matches!(cx.syscall_id(),
                fast_nr::SYSCALL_SENDTO | fast_nr::SYSCALL_RECVFROM),
            Repeat::FILE_IO => matches!(cx.syscall_id(),
                fast_nr::SYSCALL_READ | fast_nr::SYSCALL_WRITE | fast_nr::SYSCALL_READV |
                fast_nr::SYSCALL_PREAD | fast_nr::SYSCALL_PWRITE),
            0 => match cx.syscall_id() {
                fast_nr::SYSCALL_UNLINKAT | fast_nr::SYSCALL_CLOSE => cx.ret_nth(0) == 0,
                fast_nr::SYSCALL_OPENAT => (cx.ret_nth(0) as isize) >= 0
                    && cx.syscall_arg_nth(2) & crate::fs::OpenFlags::O_CREAT.bits() as usize != 0,
                _ => false,
            },
            _ => false,
        } && !crate::fs::fanotify::has_groups();
        if (checked || repeat_identity || resident) && !task.signal_work.load(Ordering::Acquire)
            && !executor::needs_preemption(task)
        {
            if resident {
                // All short-path name translations expire at full entry,
                // even if the previous trap was a fault on the same page.
                if hint.kind == 0 {
                    cx.repeat.address = 0;
                    cx.repeat.extra = 0;
                    cx.repeat.data[2] = 0; // directory and credentials
                    cx.repeat.data[7] = 0; // unlink admission
                    cx.repeat.data[8] = 0; // coarse filesystem timestamp
                }
                unsafe { hal::trap::set_resident_entry(); }
            } else if repeat_identity {
                unsafe { hal::trap::set_repeat_identity_entry(); }
            } else {
                unsafe { hal::trap::set_repeat_checked_entry(); }
            }
        } else {
            set_user_trap_entry();
        }
    }
    #[cfg(feature = "smp")]
    set_user_trap_entry();

    task.time_recorder().record_trap_return();

    let trap_cx = task.get_trap_cx();
    trap_cx.fx_restore();
    Instruction::set_float_status_clean();
    // Both trap vectors preserve the trapped a0 in the ABI return
    // register as well as the saved frame. Keep it for syscall restart.
    let old_a0 = hal::trap::restore(trap_cx);
    trap_cx.mark_fx_save();
    task.time_recorder().record_trap();
    old_a0
}

hal::define_kernel_trap_handler!(kernel_trap_handler);

/// Kernel trap handler
fn kernel_trap_handler() {
    let (trap_type, epc) = TrapType::get_debug();
    match trap_type {
        TrapType::StorePageFault(stval)
        | TrapType::LoadPageFault(stval)
        | TrapType::InstructionPageFault(stval) => {
            // warn: page fault from kernel is dangerous
            log::warn!(
                "[kernel_trap_handler] encounter page fault, addr {stval:#x} epc {epc:#x}",
            );
            // backtrace();

            let access_type = match trap_type {
                TrapType::StorePageFault(_) => PageFaultAccessType::WRITE,
                TrapType::LoadPageFault(_) => PageFaultAccessType::READ,
                TrapType::InstructionPageFault(_) => PageFaultAccessType::EXECUTE,
                _ => unreachable!(),
            };

            match current_task() {
                None => {
                    panic!(
                        "[kernel_trap_handler] cannot handle page fault, addr {stval:#x}, access type: {access_type:?}, epc: {epc:#x}"
                    );
                },
                Some(task) => {
                    let res = task.with_mut_vm_space(|vm_space|vm_space.handle_page_fault(VirtAddr::from(stval), access_type));
                    match res {
                        Ok(()) => {},
                        Err(()) => {
                            panic!(
                                "[kernel_trap_handler] cannot handle page fault, task {}, addr {stval:#x}, access type: {access_type:?}, epc: {epc:#x}",
                                task.tid()
                            );
                        }
                    }
                }
            };
        }
        TrapType::Timer => {
            // println!("interrupt: supervisor timer");
            IRQ_COUNTER.lock().add_timer_irq_cnt();
            crate::timer::timer::TIMER_MANAGER.check();
            crate::executor::defer_kernel_tick();
            set_next_trigger();
        }
        TrapType::ExternalInterrupt => {
            // println!("ExternalInterrupt");
            let manager = crate::devices::DEVICE_MANAGER.lock();
            manager.handle_irq();
        }
        TrapType::Processed => {}
        _ => {
            // error!("other exception!!");
            panic!(
                "a unsupported trap {:?} from kernel!",
                trap_type,
            );
        }
    }
}
