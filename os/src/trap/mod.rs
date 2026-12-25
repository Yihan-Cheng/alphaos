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

pub(crate) enum PendingTrap {
    Syscall(crate::syscall::SyscallId),
    Stream(crate::syscall::StreamIo),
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
        SYSCALL_BRK, SYSCALL_MADVISE, SYSCALL_MMAP, SYSCALL_MUNMAP, SYSCALL_MPROTECT,
        SYSCALL_CLOCK_GETTIME, SYSCALL_GETTIMEOFDAY, SYSCALL_RT_SIGACTION, SYSCALL_KILL,
        SYSCALL_RT_SIGPROCMASK, SYSCALL_RT_SIGRETURN, SYSCALL_PPOLL, SYSCALL_PSELECT6,
        SYSCALL_SENDTO, SYSCALL_RECVFROM, SYSCALL_READV, SYSCALL_WRITEV,
        SYSCALL_PREAD, SYSCALL_PWRITE, SYSCALL_PREADV, SYSCALL_PWRITEV,
    }
}

/// Synchronous traps return to the scheduler without constructing or
/// polling the asynchronous I/O dispatcher. Decode and advance the PC once.
#[inline(always)]
pub(crate) fn enter_user_trap(task: &Arc<TaskControlBlock>, repeat_identity: &mut bool) -> Option<PendingTrap> {
    set_kernel_trap_entry();
    let trap_type = TrapType::get();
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
        resolve_user_fault(task, addr, access);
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
            let value = match sc::start_stream(task, cx.syscall_arg_nth(0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), write) {
                Ok(ControlFlow::Continue(op)) => return Some(PendingTrap::Stream(op)),
                Ok(ControlFlow::Break(n)) => n,
                Err(e) => -e.code(),
            };
            cx.set_ret_nth(0, value as usize);
            return (value == -SysError::EINTR.code()).then_some(PendingTrap::Interrupted);
        }
        nr::SYSCALL_LSEEK => sc::sys_lseek(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1) as isize, cx.syscall_arg_nth(2)),
        nr::SYSCALL_GETPID => {
            *repeat_identity = true;
            cx.set_ret_nth(0, task.pid());
            return None;
        }
        nr::SYSCALL_GETPPID => {
            let pid = sc::sys_getppid();
            *repeat_identity = pid.is_ok();
            pid
        }
        nr::SYSCALL_OPENAT => sc::fs::open_from(task, cx.syscall_arg_nth(0) as isize, cx.syscall_arg_nth(1) as *const u8, cx.syscall_arg_nth(2) as i32, cx.syscall_arg_nth(3) as u32),
        nr::SYSCALL_UNLINKAT => sc::fs::unlink_from(task, cx.syscall_arg_nth(0) as isize, cx.syscall_arg_nth(1) as *const u8, cx.syscall_arg_nth(2) as i32),
        nr::SYSCALL_CLOSE => sc::fs::close_from(task, cx.syscall_arg_nth(0)),
        nr::SYSCALL_FSTAT => sc::fs::fstat_from(task, cx.syscall_arg_nth(0), cx.syscall_arg_nth(1)),
        nr::SYSCALL_FSTATAT => sc::sys_fstatat(cx.syscall_arg_nth(0) as isize, cx.syscall_arg_nth(1) as *const u8, cx.syscall_arg_nth(2), cx.syscall_arg_nth(3) as i32),
        nr::SYSCALL_BRK => sc::brk_from(task, VirtAddr::from(cx.syscall_arg_nth(0))),
        nr::SYSCALL_MADVISE => sc::mm::sys_madvise(VirtAddr::from(cx.syscall_arg_nth(0)), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2) as i32),
        nr::SYSCALL_MUNMAP => sc::mm::sys_munmap(VirtAddr::from(cx.syscall_arg_nth(0)), cx.syscall_arg_nth(1)),
        nr::SYSCALL_MPROTECT => sc::mm::sys_mprotect(VirtAddr::from(cx.syscall_arg_nth(0)), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2) as i32),
        nr::SYSCALL_MMAP => sc::mm::sys_mmap(VirtAddr::from(cx.syscall_arg_nth(0)), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2) as i32, cx.syscall_arg_nth(3) as i32,
            cx.syscall_arg_nth(4), cx.syscall_arg_nth(5)),
        nr::SYSCALL_CLOCK_GETTIME => sc::sys_clock_gettime(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1)),
        nr::SYSCALL_GETTIMEOFDAY => sc::sys_gettimeofday(cx.syscall_arg_nth(0)),
        nr::SYSCALL_KILL => sc::kill_from(task, cx.syscall_arg_nth(0) as isize, cx.syscall_arg_nth(1) as i32),
        nr::SYSCALL_RT_SIGACTION => sc::rt_sigaction_from(task, cx.syscall_arg_nth(0) as i32, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3)),
        nr::SYSCALL_RT_SIGPROCMASK => sc::rt_sigprocmask_from(task, cx.syscall_arg_nth(0) as i32, cx.syscall_arg_nth(1) as *const _, cx.syscall_arg_nth(2) as *mut _, cx.syscall_arg_nth(3)),
        nr::SYSCALL_RT_SIGRETURN => sc::rt_sigreturn_from(task),
        #[cfg(not(feature = "smp"))]
        nr::SYSCALL_PPOLL => match sc::io::try_poll_ready(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3)) {
            Some(res) => res,
            None => return Some(PendingTrap::Syscall(SYSCALL_PPOLL)),
        },
        nr::SYSCALL_PSELECT6 => match sc::io::try_sync_pselect6(cx.syscall_arg_nth(0) as i32, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3),
            cx.syscall_arg_nth(4), cx.syscall_arg_nth(5)) {
            Some(res) => res,
            None => return Some(PendingTrap::Syscall(SYSCALL_PSELECT6)),
        },
        nr::SYSCALL_READV..=nr::SYSCALL_PWRITEV => {
            let (id, ret) = match syscall_id {
                nr::SYSCALL_READV => (SYSCALL_READV, sc::try_sync_readv(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2))),
                nr::SYSCALL_WRITEV => (SYSCALL_WRITEV, sc::try_sync_writev(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2))),
                nr::SYSCALL_PREAD => (SYSCALL_PREAD, sc::try_sync_pread(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3))),
                nr::SYSCALL_PWRITE => (SYSCALL_PWRITE, sc::try_sync_pwrite(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3))),
                nr::SYSCALL_PREADV => (SYSCALL_PREADV, sc::try_sync_preadv(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3))),
                _ => (SYSCALL_PWRITEV, sc::try_sync_pwritev(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), cx.syscall_arg_nth(3))),
            };
            let Some(ret) = ret else { return Some(PendingTrap::Syscall(id)); };
            let value = ret.unwrap_or_else(|e| -e.code());
            cx.set_ret_nth(0, value as usize);
            return (value == -SysError::EINTR.code()).then_some(PendingTrap::Interrupted);
        }
        #[cfg(not(feature = "smp"))]
        nr::SYSCALL_SENDTO | nr::SYSCALL_RECVFROM if cx.syscall_arg_nth(4) == 0
            && (cx.syscall_arg_nth(3) == 0 || syscall_id == nr::SYSCALL_SENDTO && cx.syscall_arg_nth(3) == 0x4000) =>
        {
            let send = syscall_id == nr::SYSCALL_SENDTO;
            match sc::net::local_socket_io(task, cx.syscall_arg_nth(0), cx.syscall_arg_nth(1), cx.syscall_arg_nth(2), send) {
                Some(ControlFlow::Continue(op)) => return Some(PendingTrap::Stream(op)),
                Some(ControlFlow::Break(result)) => result,
                None => return dispatch_other(task, syscall_id, repeat_identity),
            }
        }
        _ => return dispatch_other(task, syscall_id, repeat_identity),
    };
    // sigreturn may have replaced the entire frame, including a0.
    task.get_trap_cx().set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
    None
}

#[inline(never)]
fn dispatch_other(task: &Arc<TaskControlBlock>, syscall_id: usize, repeat_identity: &mut bool)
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
        *repeat_identity = result.is_ok();
        cx.set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
        return None;
    }
    let _sum = SumGuard::new();
    #[cfg(not(feature = "smp"))]
    if id == SYSCALL_SENDTO && matches!(cx.syscall_arg_nth(3), 0 | 0x4000) {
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
    match enter_user_trap(current_task().unwrap(), &mut false) {
        None => false,
        Some(work) => handle_pending_trap(work).await,
    }
}

pub(crate) async fn handle_pending_trap(work: PendingTrap) -> bool {
    let trap_type = match work {
        PendingTrap::Interrupted => return true,
        #[cfg(not(feature = "smp"))]
        PendingTrap::Delivered => return false,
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
pub fn trap_return(task: &TaskControlBlock, repeat_identity: bool) {
    unsafe {
        Instruction::disable_interrupt();  
    }
    // No task switch can change the parent or credentials in this
    // uniprocessor slice. Check deferred work again with IRQs masked.
    // Interrupts and faults always use the complete saved context.
    if !cfg!(feature = "smp") && repeat_identity
        && !task.signal_work.load(Ordering::Acquire)
        && !executor::higher_priority_ready(task) && !executor::time_slice_elapsed(task)
    {
        unsafe { hal::trap::set_repeat_identity_entry(); }
    } else {
        set_user_trap_entry();
    }

    task.time_recorder().record_trap_return();

    let trap_cx = task.get_trap_cx();

    // handler the signal before return
    // task.check_and_handle(is_intr);

    // restore float pointer and set status
    trap_cx.fx_restore();
    
    Instruction::set_float_status_clean();
    // restore
    hal::trap::restore(trap_cx);
    
    trap_cx.mark_fx_save();

    // set up time recorder for trap
    task.time_recorder().record_trap();
    // info!("[in record trap] task id: {}kernel_time:{:?}",task.tid(),task.time_recorder().kernel_time());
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
