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
    // Bypass the sparse syscall-number decoder for the most common calls.
    // Return through the normal signal, scheduling and accounting path.
    use crate::syscall::SyscallId::*;
    if syscall_id == SYSCALL_GETPID as usize {
        *repeat_identity = true;
        cx.set_ret_nth(0, task.pid());
        return None;
    }
    if syscall_id == SYSCALL_GETPPID as usize {
        let pid = crate::syscall::sys_getppid();
        *repeat_identity = pid.is_ok();
        cx.set_ret_nth(0, pid.unwrap_or_else(|e| -e.code()) as usize);
        return None;
    }
    if syscall_id == SYSCALL_READ as usize || syscall_id == SYSCALL_WRITE as usize {
        let _sum = SumGuard::new();
        use core::ops::ControlFlow;
        let [fd, ptr, len] = core::array::from_fn(|i| cx.syscall_arg_nth(i));
        let write = syscall_id == SYSCALL_WRITE as usize;
        let result = match crate::syscall::start_stream(task, fd, ptr, len, write) {
            Ok(ControlFlow::Continue(op)) => return Some(PendingTrap::Stream(op)),
            Ok(ControlFlow::Break(n)) => n,
            Err(e) => -e.code(),
        };
        cx.set_ret_nth(0, result as usize);
        return (result == -SysError::EINTR.code()).then_some(PendingTrap::Interrupted);
    }
    if syscall_id == SYSCALL_LSEEK as usize {
        let result = crate::syscall::sys_lseek(cx.syscall_arg_nth(0), cx.syscall_arg_nth(1) as isize,
            cx.syscall_arg_nth(2));
        cx.set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
        return None;
    }
    if syscall_id == SYSCALL_BRK as usize || syscall_id == SYSCALL_MADVISE as usize {
        let _sum = SumGuard::new();
        let addr = VirtAddr::from(cx.syscall_arg_nth(0));
        let result = if syscall_id == SYSCALL_BRK as usize {
            crate::syscall::sys_brk(addr)
        } else {
            crate::syscall::mm::sys_madvise(addr, cx.syscall_arg_nth(1), cx.syscall_arg_nth(2) as i32)
        };
        cx.set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
        return None;
    }
    // These descriptor operations never suspend. Keep the original VFS
    // entry points, including their access checks and error translation.
    if syscall_id == SYSCALL_UNLINKAT as usize || syscall_id == SYSCALL_OPENAT as usize
        || syscall_id == SYSCALL_CLOSE as usize {
        let _sum = SumGuard::new();
        let fd = cx.syscall_arg_nth(0);
        let result = if syscall_id == SYSCALL_CLOSE as usize {
            crate::syscall::sys_close(fd)
        } else {
            let path = cx.syscall_arg_nth(1) as *const u8;
            let flags = cx.syscall_arg_nth(2) as i32;
            if syscall_id == SYSCALL_UNLINKAT as usize {
                crate::syscall::fs::unlink_from(task, fd as isize, path, flags)
            } else {
                crate::syscall::sys_openat(fd as isize, path, flags, cx.syscall_arg_nth(3) as u32)
            }
        };
        task.get_trap_cx().set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
        return None;
    }
    if syscall_id == SYSCALL_MMAP as usize || syscall_id == SYSCALL_MUNMAP as usize
        || syscall_id == SYSCALL_MPROTECT as usize {
        let _sum = SumGuard::new();
        let addr = VirtAddr::from(cx.syscall_arg_nth(0));
        let len = cx.syscall_arg_nth(1);
        let result = if syscall_id == SYSCALL_MUNMAP as usize {
            crate::syscall::mm::sys_munmap(addr, len)
        } else if syscall_id == SYSCALL_MPROTECT as usize {
            crate::syscall::mm::sys_mprotect(addr, len, cx.syscall_arg_nth(2) as i32)
        } else {
            crate::syscall::mm::sys_mmap(addr, len, cx.syscall_arg_nth(2) as i32,
                cx.syscall_arg_nth(3) as i32, cx.syscall_arg_nth(4), cx.syscall_arg_nth(5))
        };
        cx.set_ret_nth(0, result.unwrap_or_else(|e| -e.code()) as usize);
        return None;
    }
    // All these calls complete synchronously. Reuse the same handlers
    // and SUM guard without a second enum dispatch on each invocation.
    if matches!(syscall_id, n if n == SYSCALL_CLOCK_GETTIME as usize
        || n == SYSCALL_GETTIMEOFDAY as usize || n == SYSCALL_FSTAT as usize
        || n == SYSCALL_KILL as usize || n == SYSCALL_RT_SIGACTION as usize
        || n == SYSCALL_RT_SIGPROCMASK as usize)
    {
        let _sum = SumGuard::new();
        let a0 = cx.syscall_arg_nth(0);
        let a1 = cx.syscall_arg_nth(1);
        let result = if syscall_id == SYSCALL_CLOCK_GETTIME as usize {
            crate::syscall::sys_clock_gettime(a0, a1)
        } else if syscall_id == SYSCALL_GETTIMEOFDAY as usize {
            crate::syscall::sys_gettimeofday(a0)
        } else if syscall_id == SYSCALL_FSTAT as usize {
            crate::syscall::sys_fstat(a0, a1)
        } else if syscall_id == SYSCALL_KILL as usize {
            crate::syscall::sys_kill(a0 as isize, a1 as i32)
        } else if syscall_id == SYSCALL_RT_SIGACTION as usize {
            crate::syscall::sys_rt_sigaction(a0 as i32, a1, cx.syscall_arg_nth(2), cx.syscall_arg_nth(3))
        } else {
            crate::syscall::sys_rt_sigprocmask(a0 as i32, a1 as *const _, cx.syscall_arg_nth(2) as *mut _, cx.syscall_arg_nth(3))
        };
        task.get_trap_cx().set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
        return None;
    }
    if syscall_id == SYSCALL_PSELECT6 as usize {
        let _sum = SumGuard::new();
        let [n, rd, wr, ex, timeout, mask] = core::array::from_fn(|i| cx.syscall_arg_nth(i));
        let Some(res) = crate::syscall::io::try_sync_pselect6(n as i32, rd, wr, ex, timeout, mask)
            else { return Some(PendingTrap::Syscall(SYSCALL_PSELECT6)); };
        cx.set_ret_nth(0, res.unwrap_or_else(|e| -e.code()) as usize);
        return None;
    }
    if syscall_id == SYSCALL_RT_SIGRETURN as usize {
        // This syscall restores the entire frame, including the return
        // register. Use its restored value just like sync_syscall does.
        let result = crate::syscall::sys_rt_sigreturn();
        task.get_trap_cx().set_ret_nth(0, result.unwrap_or_else(|err| -err.code()) as usize);
        return None;
    }
    #[cfg(not(feature = "smp"))]
    if (syscall_id == SYSCALL_SENDTO as usize || syscall_id == SYSCALL_RECVFROM as usize)
        && cx.syscall_arg_nth(4) == 0 {
        let flags = cx.syscall_arg_nth(3);
        let send = syscall_id == SYSCALL_SENDTO as usize;
        if flags == 0 || (send && flags == 0x4000) {
            let [fd, ptr, len] = core::array::from_fn(|i| cx.syscall_arg_nth(i));
            if let Some(result) = crate::syscall::net::local_socket_io(task, fd, ptr, len, send) {
                match result {
                    core::ops::ControlFlow::Continue(op) => return Some(PendingTrap::Stream(op)),
                    core::ops::ControlFlow::Break(r) =>
                        cx.set_ret_nth(0, r.unwrap_or_else(|e| -e.code()) as usize),
                }
                return None;
            }
        }
    }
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
pub fn trap_return(task: &Arc<TaskControlBlock>, repeat_identity: bool) {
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
