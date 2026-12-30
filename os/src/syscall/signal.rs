// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! signal related syscall

use core::task::Waker;
use core::time::Duration;

use alloc::collections::binary_heap::BinaryHeap;
use alloc::collections::vec_deque::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use hal::instruction::{Instruction, InstructionHal};
use hal::println;
use hal::signal::SigStack;
use hal::{
    trap::TrapContextHal,
    signal::*,
};
use log::*;
use super::{SysError,SysResult};
use crate::mm::UserPtrRaw;
use crate::sync::mutex::SpinNoIrqLock;
use crate::{processor, timer};
use crate::processor::context::SumGuard;
use crate::processor::processor::current_processor;
use crate::signal::*;
use crate::task::{current_task,INITPROC_PID};
use crate::processor::processor::current_trap_cx;
use crate::task::manager::{PROCESS_GROUP_MANAGER, TASK_MANAGER};
use crate::timer::ffi::TimeSpec;
use crate::timer::timed_task::suspend_timeout;
use crate::utils::suspend_now;

/// syscall: kill
pub fn sys_kill(pid: isize, signo: i32) -> SysResult {
    kill_from(current_task().unwrap(), pid, signo)
}

pub(crate) fn kill_from(cur_task: &Arc<crate::task::task::TaskControlBlock>, pid: isize, signo: i32) -> SysResult {
    if signo < 0 || signo as usize > SIGRTMAX {
        return Err(SysError::EINVAL);
    }
    #[cfg(not(feature = "smp"))]
    if pid > 0 && pid as usize == cur_task.pid() && cur_task.is_leader() {
        if signo == 0 { return Ok(0); }
        // The running sole recipient needs no wakeup, even for a blocked
        // signal. Still enqueue it normally and defer delivery until the
        // usual signal and rescheduling checks on the way back to user mode.
        if cur_task.with_mut_thread_group(|group| group.only_member(cur_task.tid())) {
            let mut signals = cur_task.sig_manager.lock();
            signals.receive(SigInfo {
                si_signo: signo as usize, si_code: SigInfo::USER, si_pid: Some(cur_task.pid()),
            });
            cur_task.signal_work.store(true, core::sync::atomic::Ordering::Release);
            return Ok(0);
        }
    }
    log::debug!("[sys_kill]: task {} sending signo: {} to pid: {}", cur_task.tid(), signo, pid);

    match pid {
        0 => {
            let group = PROCESS_GROUP_MANAGER
                .get_group(cur_task.pgid())
                .ok_or(SysError::ESRCH)?;
            if signo != 0 {
                for process in group
                    .into_iter()
                    .filter_map(|inner| inner.upgrade())
                    .filter(|inner| inner.is_leader())
                {
                    process.recv_sigs_process_level(SigInfo {
                        si_signo: signo as usize,
                        si_code: SigInfo::USER,
                        si_pid: Some(cur_task.pid()),
                    });
                }
            }
        }
        -1 => {
            if signo != 0 {
                TASK_MANAGER.for_each_task(|task| {
                    if task.tid() == INITPROC_PID || task.pid() == cur_task.pid() {
                        return;
                    }
                    if task.is_leader() {
                        task.recv_sigs_process_level(SigInfo {
                            si_signo: signo as usize,
                            si_code: SigInfo::USER,
                            si_pid: Some(cur_task.pid()),
                        });
                    }
                });
            }
        }
        _ if pid < -1 => {
            let target_pgid = (-pid) as usize;
            let group = PROCESS_GROUP_MANAGER
                .get_group(target_pgid)
                .ok_or(SysError::ESRCH)?;
            let mut found = false;
            for process in group
                .into_iter()
                .filter_map(|t| t.upgrade())
                .filter(|t| t.is_leader())
            {
                found = true;
                if signo != 0 {
                    process.recv_sigs_process_level(SigInfo {
                        si_signo: signo as usize,
                        si_code: SigInfo::USER,
                        si_pid: Some(cur_task.pid()),
                    });
                }
            }
            if !found {
                return Err(SysError::ESRCH);
            }
        }
        _ if pid > 0 => {
            if pid as usize == cur_task.pid() {
                if signo != 0 {
                    let info = SigInfo {
                        si_signo: signo as usize,
                        si_code: SigInfo::USER,
                        si_pid: Some(pid as usize),
                    };
                    if cur_task.is_leader() {
                        cur_task.recv_sigs_process_level(info);
                    } else {
                        cur_task.get_leader().recv_sigs_process_level(info);
                    }
                }
            } else if let Some(task) = TASK_MANAGER.get_task(pid as usize) {
                let target = if task.is_leader() {
                    task
                } else {
                    task.get_leader()
                };
                if signo != 0 {
                    target.recv_sigs_process_level(SigInfo {
                        si_signo: signo as usize,
                        si_code: SigInfo::USER,
                        si_pid: Some(cur_task.pid()),
                    });
                }
            } else {
                return Err(SysError::ESRCH);
            }
        }
        _ => {}
    }
    Ok(0)
}


// Keep unaligned fallbacks out of the main ABI copies. Inlining merges
// both arms into a bytewise copy on RV64 even for an aligned user stack.
// Callers validate the exact extent under the VM guard before either form.
#[cold]
#[inline(never)]
unsafe fn read_packed_signal<T: Copy>(p: *const T) -> T {
    unsafe { p.read_unaligned() }
}

#[cold]
#[inline(never)]
unsafe fn write_packed_signal<T: Copy>(p: *mut T, value: T) {
    unsafe { p.write_unaligned(value) }
}

/// syscall: rt_sigaction
pub fn sys_rt_sigaction(
    signo: i32,
    action: usize,
    old_action: usize,
    sigsetsize: usize,
) -> SysResult {
    rt_sigaction_from(current_task().unwrap(), signo, action, old_action, sigsetsize)
}

pub(crate) fn rt_sigaction_from(task: &crate::task::task::TaskControlBlock, signo: i32, action: usize, old_action: usize, sigsetsize: usize) -> SysResult {
    if sigsetsize != core::mem::size_of::<SigSet>() {
        return Err(SysError::EINVAL);
    }
    if signo <= 0
        || signo as usize > SIGRTMAX
        || signo as usize == SIGKILL
        || signo as usize == SIGSTOP
    {
        return Err(SysError::EINVAL);
    }
    if action == 0 && old_action == 0 { return Ok(0); }

    // On UP no other thread can join or leave the group in this
    // synchronous syscall. Check membership before taking either lock.
    #[cfg(not(feature = "smp"))]
    let sole = action != 0 && task.with_thread_group(|tg| tg.only_member(task.tid()));
    // sig_manager -> VM matches sigprocmask and signal frame setup.
    // Copy the input before touching old_action (the two may alias).
    // Reading three words must still work at the end of a mapped page.
    let mut sig_manager = task.sig_manager.lock();
    let mut vm = task.get_vm_space().lock();
    let parsed_new_action = if action != 0 {
        let checked = UserPtrRaw::new(action as *const KernelSigActionNoRestorer)
            .ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
        let base = if action & 7 == 0 {
            *checked.to_ref()
        } else {
            unsafe { read_packed_signal(action as *const KernelSigActionNoRestorer) }
        };
        let (sa_restorer, mut mask) = if base.sa_flags as u32 & SigActionFlag::SA_RESTORER.bits() != 0 {
            let last = action + size_of::<KernelSigActionNoRestorer>();
            // Only the optional fourth word may extend into another
            // page. Stay on the validated page unless its last byte differs.
            if (last + size_of::<SigSet>() - 1) / crate::config::PAGE_SIZE
                != (last - 1) / crate::config::PAGE_SIZE {
                UserPtrRaw::new(last as *const SigSet)
                    .ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
            }
            let bits = unsafe {
                let ptr = last as *const SigSet;
                if last & 7 == 0 { ptr.read() } else { read_packed_signal(ptr) }
            };
            (base.sa_mask[0].bits(), bits)
        } else {
            (0, base.sa_mask[0])
        };
        mask.remove(SigSet::SIGKILL | SigSet::SIGSTOP);
        Some(SigAction {
            sa_handler: base.sa_handler, sa_flags: base.sa_flags,
            sa_restorer, sa_mask: [mask],
        })
    } else {
        None
    };

    let k_sig_hand = &sig_manager.sig_handler[signo as usize];
    if old_action != 0 {
        // Take one snapshot. For a user action the internal handler already
        // is the ABI value. The short ABI does not have a restorer word.
        let mut old_sa = k_sig_hand.sa;
        let abi = SigActionFlag::SA_RESTORER.bits() as usize;
        let flags = old_sa.sa_flags | parsed_new_action.map_or(0, |a| a.sa_flags);
        let mut long = sig_manager.uses_sa_restorer || flags & abi != 0;
        if !k_sig_hand.is_user {
            old_sa.sa_handler = if old_sa.sa_handler == ign_sig_handler as *const () as usize {
                SIG_IGN
            } else {
                SIG_DFL
            };
        }
        old_sa.sa_mask[0].remove(SigSet::SIGKILL | SigSet::SIGSTOP);
        long |= parsed_new_action.is_none() && old_sa.sa_handler == SIG_DFL
            && old_sa.sa_flags == 0 && old_sa.sa_mask[0].is_empty();
        // The optional mask word can cross a protection boundary.
        // Check the precise extent before the first store, even if act
        // and oldact overlap. The input has already been copied above.
        if long {
            put_signal_value(&mut vm, old_action, KernelSigActionWithRestorer {
                sa_handler: old_sa.sa_handler, sa_flags: old_sa.sa_flags,
                sa_restorer: old_sa.sa_restorer, sa_mask: old_sa.sa_mask,
            })?;
        } else {
            put_signal_value(&mut vm, old_action, KernelSigActionNoRestorer {
                sa_handler: old_sa.sa_handler, sa_flags: old_sa.sa_flags, sa_mask: old_sa.sa_mask,
            })?;
        }
    }
    let Some(sa) = parsed_new_action else { return Ok(0); };
    #[cfg(not(feature = "smp"))]
    if sole {
        let restorer = sa.sa_flags & SigActionFlag::SA_RESTORER.bits() as usize != 0;
        if !k_sig_hand.is_user || k_sig_hand.sa != sa || restorer && !sig_manager.uses_sa_restorer {
            // No sibling needs the update. Keep the signal lock until the
            // new action (including ignored and exec masks) is published.
            drop(vm);
            return publish_disposition(task, signo as usize, sa, Some(&mut sig_manager));
        }
        // Repeated installations still read and compare every user word
        // before copying the prior disposition. Any change goes through
        // mask canonicalization, validation and publication again.
        if old_action != 0 && (action | old_action) & 7 == 0 && restorer == sig_manager.uses_sa_restorer {
            use crate::config::PAGE_SIZE;
            let len = if restorer { size_of::<KernelSigActionWithRestorer>() }
                else { size_of::<KernelSigActionNoRestorer>() };
            let Some(address) = vm.repeat_word(old_action, len, true) else { return Ok(0); };
            // After any output COW, reuse the same private frame for an
            // input wholly on its first page. Require independent read
            // permission even on architectures with write-only mappings.
            let extra = if action / PAGE_SIZE == old_action / PAGE_SIZE
                && action % PAGE_SIZE <= PAGE_SIZE - len && vm.resident_input(action, len)
            {
                address - old_action % PAGE_SIZE + action % PAGE_SIZE
            } else {
                let Some(src) = vm.repeat_word(action, len, false) else { return Ok(0); };
                src
            };
            let hint = &mut task.get_trap_cx().repeat;
            hint.fd_or_signo = signo as usize;
            hint.address = address;
            hint.extra = extra;
            hint.data[0] = sa.sa_handler;
            hint.data[1] = sa.sa_flags;
            hint.data[2] = if restorer { sa.sa_restorer } else { sa.sa_mask[0].bits() };
            hint.data[3] = sa.sa_mask[0].bits();
            hint.data[4] = usize::from(restorer);
            hint.kind = hal::trap::Repeat::ACTION;
        }
        return Ok(0);
    }

    drop(vm);
    drop(sig_manager);
    publish_disposition(task, signo as usize, sa, None)
}

#[inline(always)]
fn put_signal_value<T: Copy>(vm: &mut crate::mm::vm::UserVmSpace, addr: usize, value: T) -> Result<(), SysError> {
    let ptr = addr as *mut T;
    let checked = UserPtrRaw::new(ptr).ensure_write(vm).ok_or(SysError::EFAULT)?;
    if ptr.is_aligned() {
        checked.write(value);
    } else {
        unsafe { write_packed_signal(ptr, value); }
    }
    Ok(())
}

// Keep action construction, group propagation and potential table COW
// outside the register set for queries and identical reinstallations.
#[inline(never)]
fn publish_disposition(task: &crate::task::task::TaskControlBlock, signo: usize,
    mut sig_action: SigAction, sole: Option<&mut SigManager>) -> SysResult {
    let new_sigaction = match sig_action.sa_handler {
        SIG_DFL => {
            let mut dfl = KSigAction::new(signo, false);
            dfl.sa.sa_flags = sig_action.sa_flags;
            dfl.sa.sa_restorer = sig_action.sa_restorer;
            dfl.sa.sa_mask = sig_action.sa_mask;
            dfl
        }
        SIG_IGN => {
            sig_action.sa_handler = ign_sig_handler as *const () as usize;
            KSigAction {
                sa: sig_action,
                is_user: false,
            }
        }
        SIG_ERR => {
            return Err(SysError::EINVAL);
        }
        _ => KSigAction {
            sa: sig_action,
            is_user: true,
        },
    };
    if let Some(manager) = sole {
        manager.set_sigaction(signo, new_sigaction);
    } else {
        task.set_sigaction(signo, new_sigaction);
    }
    Ok(0)
}

const SIGBLOCK: i32 = 0;
const SIGUNBLOCK: i32 = 1;
const SIGSETMASK: i32 = 2;

/// syscall: rt_sigprocmask
pub fn sys_rt_sigprocmask(
    how: i32,
    set: *const SigSet,
    old_set: *mut SigSet,
    sigsetsize: usize,
) -> SysResult {
    rt_sigprocmask_from(current_task().unwrap(), how, set, old_set, sigsetsize)
}

pub(crate) fn rt_sigprocmask_from(task: &crate::task::task::TaskControlBlock, how: i32, set: *const SigSet, old_set: *mut SigSet, sigsetsize: usize) -> SysResult {
    if sigsetsize != core::mem::size_of::<SigSet>() {
        return Err(SysError::EINVAL);
    }
    // Queries ignore how. A completely empty query needs no locks.
    if set.is_null() {
        if old_set.is_null() { return Ok(0); }
    } else if !matches!(how, SIGBLOCK | SIGUNBLOCK | SIGSETMASK) {
        return Err(SysError::EINVAL);
    }

    let mut sig_manager = task.sig_manager.lock();
    let mut vm = task.get_vm_space().lock();
    let old = sig_manager.blocked_sigs;
    let _sum_guard = SumGuard::new();
    const { assert!(size_of::<SigSet>() == size_of::<usize>()); }
    // Copy first. Even partially overlapping addresses must exchange
    // the original masks. An aligned native word cannot straddle pages.
    let next = if set.is_null() {
        None
    } else {
        let word = set.cast::<usize>();
        let bits = if word.is_aligned() {
            vm.ensure_read_page(word as usize).map_err(|_| SysError::EFAULT)?;
            // Take one snapshot from the aligned, checked user word. Without
            // volatile the RV64 backend can merge this with the packed load
            // and generate eight byte loads even on a native stack.
            unsafe { word.read_volatile() }
        } else {
            let _checked = UserPtrRaw::new(word).ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
            unsafe { read_packed_signal(word) }
        };
        let mask = SigSet::from_bits_truncate(bits);
        Some(match how {
            SIGBLOCK => old | mask,
            SIGUNBLOCK => old - mask,
            _ => mask,
        })
    };
    if !old_set.is_null() {
        // Check the full output span before publishing a new mask.
        // The input was copied above even if both pointers alias.
        if old_set.cast::<usize>().is_aligned() {
            vm.ensure_write_page(old_set as usize).map_err(|_| SysError::EFAULT)?;
            // SAFETY: one native word fits the page. The VM and SUM
            // guards cover the store and COW was resolved above.
            unsafe { old_set.write(old); }
        } else {
            put_signal_value(&mut vm, old_set as usize, old)?;
        }
    }
    if let Some(mask) = next {
        sig_manager.set_sigmask(mask);
    }
    Ok(0)
}

/// syscall: rt_sigreturn
pub fn sys_rt_sigreturn() -> SysResult {
    rt_sigreturn_from(current_task().unwrap())
}

pub(crate) fn rt_sigreturn_from(task: &crate::task::task::TaskControlBlock) -> SysResult {
    let _sum_guard = SumGuard::new();
    let mut sig_manager = task.sig_manager.lock();
    let ucontext_ptr = sig_manager
        .pop_ucontext()
        .unwrap_or_else(|| task.sig_ucontext_ptr());
    task.set_sig_ucontext_ptr(sig_manager.top_ucontext());
    if ucontext_ptr == 0 {
        return Err(SysError::EINVAL);
    }
    let mut vm = task.get_vm_space().lock();
    let frame = UserPtrRaw::new(ucontext_ptr as *const UContext)
        .ensure_read(&mut vm)
        .ok_or(SysError::EFAULT)?;
    // Read the saved mask, PC, integer and floating-point registers in place.
    let ucontext = frame.to_ref();
    // restore the old sig mask (never block SIGKILL or SIGSTOP)
    let mut restored_mask = SigSet::from_bits_truncate(ucontext.uc_sigmask);
    restored_mask.remove(SigSet::SIGKILL | SigSet::SIGSTOP);
    sig_manager.blocked_sigs = restored_mask;
    sig_manager.wake_sigs = !restored_mask;
    // Keep the VM pinned until the last register has been read.
    let cx = task.get_trap_cx();
    unsafe { ucontext.restore_old_context(cx) };
    drop(vm);
    drop(sig_manager);
    Ok(cx.ret_nth(0) as isize)
}

/// sigpending() returns the set of signals that are pending for
/// delivery to the calling thread (i.e., the signals which have been
/// raised while blocked).  The mask of pending signals is returned in
/// set.
pub fn sys_rt_sigpending(set_ptr: *mut SigSet, sigsetsize: usize) -> SysResult {
    if sigsetsize != core::mem::size_of::<SigSet>() {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap().clone();
    let sets = task.sig_manager.lock().pending_sigs();
    UserPtrRaw::new(set_ptr)
        .ensure_write(&mut task.vm_space.lock())
        .ok_or(SysError::EFAULT)?
        .write(sets);
    Ok(0)
}

/// suspends execution of the calling thread until one
/// of the signals in set is pending (If one of the signals in set is
/// already pending for the calling thread, sigwaitinfo() will return
/// immediately.)
pub async fn sys_rt_sigtimedwait(
    set_ptr: usize,
    info_ptr: usize,
    timeout_ptr: usize,
    sigsetsize: usize,
) -> SysResult {
    if sigsetsize != core::mem::size_of::<SigSet>() {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap().clone();
    let raw_set = *UserPtrRaw::new(set_ptr as *const usize)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?
        .to_ref();
    let mut set = SigSet::from_bits_truncate(raw_set);
    set.remove(SigSet::SIGKILL | SigSet::SIGSTOP);

    let timeout_opt = if timeout_ptr != 0 {
        let ts = *UserPtrRaw::new(timeout_ptr as *const TimeSpec)
            .ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?
            .to_ref();
        if !ts.is_valid() {
            return Err(SysError::EINVAL);
        }
        let d: Duration = ts.into();
        Some(d)
    } else {
        None
    };

    let write_siginfo = |task: &Arc<crate::task::task::TaskControlBlock>, si: SigInfo| -> SysResult {
        if info_ptr != 0 {
            let mut linux_si = LinuxSigInfo::default();
            linux_si.si_signo = si.si_signo as i32;
            linux_si.si_code = si.si_code;
            linux_si._pad[0] = si.si_pid.unwrap_or(0) as i32;
            linux_si._pad[1] = si.si_pid.unwrap_or(0) as i32;
            UserPtrRaw::new(info_ptr as *mut LinuxSigInfo)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?
                .write(linux_si);
        }
        Ok(si.si_signo as isize)
    };

    let immediate = task.with_mut_sig_manager(|sig_manager| {
        if let Some(si) = sig_manager.dequeue_expected_one(set) {
            Some(si)
        } else {
            sig_manager.wake_sigs = set | !sig_manager.blocked_sigs | SigSet::SIGKILL | SigSet::SIGSTOP;
            None
        }
    });
    if let Some(si) = immediate {
        return write_siginfo(&task, si);
    }

    if let Some(dur) = timeout_opt {
        if dur.is_zero() {
            return Err(SysError::EAGAIN);
        }
        task.set_interruptable();
        suspend_timeout(&task, dur).await;
    } else {
        task.set_interruptable();
        suspend_now().await;
    }
    task.set_running();

    if let Some(si) = task.with_mut_sig_manager(|sig_manager| sig_manager.dequeue_expected_one(set)) {
        return write_siginfo(&task, si);
    }

    let interrupted = task.with_sig_manager(|sig_manager| {
        sig_manager.check_pending_flag(!sig_manager.blocked_sigs)
    });
    if interrupted {
        return Err(SysError::EINTR);
    }
    Err(SysError::EAGAIN)
}

/// syscall: rt_sigsuspend
pub async fn sys_rt_sigsuspend(mask_ptr: usize, sigsetsize: usize) -> SysResult {
    if sigsetsize != core::mem::size_of::<SigSet>() {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap().clone();
    let raw_mask = *UserPtrRaw::new(mask_ptr as *const usize)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?
        .to_ref();
    let mut mask = SigSet::from_bits_truncate(raw_mask);
    mask.remove(SigSet::SIGSTOP | SigSet::SIGKILL);

    let mut oldmask = SigSet::empty();
    let already_pending = task.with_mut_sig_manager(|sig_manager| {
        oldmask = sig_manager.blocked_sigs;
        sig_manager.blocked_sigs = mask;
        let deliverable = (!mask & !sig_manager.ignored_sets()) | SigSet::SIGKILL | SigSet::SIGSTOP;
        if sig_manager.check_pending_flag(deliverable) {
            sig_manager.saved_sigmask = Some(oldmask);
            task.signal_work.store(true, core::sync::atomic::Ordering::Release);
            true
        } else {
            sig_manager.wake_sigs = deliverable;
            false
        }
    });
    if already_pending {
        return Err(SysError::EINTR);
    }

    task.set_interruptable();
    suspend_now().await;
    task.set_running();
    task.with_mut_sig_manager(|sig_manager| {
        sig_manager.saved_sigmask = Some(oldmask);
        task.signal_work.store(true, core::sync::atomic::Ordering::Release);
    });
    Err(SysError::EINTR)
}


/// tkill() sends the signal sig to a thread with tid
pub fn sys_tkill(tid: isize, sig: i32) -> SysResult {
    log::debug!("[sys_tkill] {} {}", tid, sig);
    if sig < 0 || sig as usize > SIGRTMAX || tid <= 0 {
        return Err(SysError::EINVAL);
    }
    let cur_task = current_task().unwrap();
    let task = TASK_MANAGER.get_task(tid as usize).ok_or(SysError::ESRCH)?;
    if sig != 0 {
        task.recv_sigs(SigInfo {
            si_signo: sig as usize,
            si_code: SigInfo::TKILL,
            si_pid: Some(cur_task.pid()),
        });
    }
    Ok(0)
}

/// sends the signal sig to the thread with the thread ID tid in the thread group tgid
pub fn sys_tgkill(tgid: isize, tid: isize, signo: i32) -> SysResult {
    log::debug!("[sys_tgkill] {} {} {}", tgid, tid, signo);
    if signo < 0 || signo as usize > SIGRTMAX || tid <= 0 || tgid <= 0 {
        return Err(SysError::EINVAL);
    }
    let cur_task = current_task().unwrap();
    let task = TASK_MANAGER.get_task(tgid as usize).ok_or(SysError::ESRCH)?;
    if task.is_leader() {
        task.with_mut_thread_group(|thread_group| -> SysResult {
            for thread in thread_group.iter() {
                if thread.tid() == tid as usize {
                    if signo != 0 {
                        thread.recv_sigs(SigInfo {
                            si_signo: signo as usize,
                            si_code: SigInfo::TKILL,
                            si_pid: Some(cur_task.pid()),
                        });
                    }
                    return Ok(0);
                }
            }
            Err(SysError::ESRCH)
        })
    } else {
        Err(SysError::ESRCH)
    }
}

pub const SS_ONSTACK: u32 = 1;
pub const SS_DISABLE: u32 = 2;

pub fn sys_signalstack(ss_ptr: usize, old_ss_ptr: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let current_sp = *task.get_trap_cx().sp();
    let current_ss = task.get_signal_stack();
    let on_alt_stack = current_ss.map_or(false, |s| s.on_sig_stack(current_sp));

    if old_ss_ptr != 0 {
        let dst = UserPtrRaw::new(old_ss_ptr as *mut SigStack)
            .ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        if let Some(mut stack) = current_ss {
            if stack.on_sig_stack(current_sp) {
                stack.ss_flags = SS_ONSTACK as i32;
            } else if stack.is_disabled() {
                stack.ss_flags = SS_DISABLE as i32;
            } else {
                stack.ss_flags = 0;
            }
            dst.write(stack);
        } else {
            let no_stack = SigStack {
                ss_sp: 0,
                ss_flags: SS_DISABLE as i32,
                ss_size: 0,
            };
            dst.write(no_stack);
        }
    }

    if ss_ptr != 0 {
        let src = UserPtrRaw::new(ss_ptr as *const SigStack)
            .ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        let stack = *src.to_ref();
        if on_alt_stack {
            return Err(SysError::EPERM);
        }
        let flags = stack.ss_flags as u32;
        if (flags & !SS_DISABLE) != 0 {
            return Err(SysError::EINVAL);
        }
        if (flags & SS_DISABLE) != 0 {
            task.set_signal_stack(None);
        } else {
            if stack.ss_size < SigStack::MINSIGSTKSZ {
                return Err(SysError::ENOMEM);
            }
            task.set_signal_stack(Some(SigStack {
                ss_sp: stack.ss_sp,
                ss_flags: 0,
                ss_size: stack.ss_size,
            }));
        }
    }

    Ok(0)
}
