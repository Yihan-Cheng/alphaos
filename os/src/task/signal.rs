//! task signal related implement

use core::{sync::atomic::Ordering, future::Future, pin::Pin, task::{Context, Poll}};

use alloc::sync::Arc;
use fatfs::info;
use hal::{addr::VirtAddr, println, signal::{sigreturn_trampoline_addr, SigStack, UContext, UContextHal}, trap::TrapContextHal};

use crate::{mm::{vm::UserVmSpaceHal, UserPtrRaw}, signal::{core_sig_handler, KSigAction, LinuxSigInfo, SigAction, SigActionFlag, SigHandler, SigInfo, SigSet, SIGCHLD, SIGKILL, SIGSEGV, SIGSTOP}, task::INITPROC_PID, trap::trap_return};

use super::task::TaskControlBlock;


/// for the signal mechanism
impl TaskControlBlock {
    /// once the leader thread change the sig action
    /// all its follower should change
    pub fn set_sigaction(&self, signo: usize, sigaction: KSigAction) {
        self.with_mut_thread_group(|tg| {
            if tg.len() == 1 && tg.iter_tid().next() == Some(&self.tid()) {
                self.sig_manager.lock().set_sigaction(signo, sigaction);
                return;
            }
            for thread in tg.iter() {
                thread.sig_manager.lock().set_sigaction(signo, sigaction);
            }
        })
    }

    fn reset_sigaction_other_threads(&self, signo: usize, sigaction: KSigAction) {
        let my_tid = self.tid();
        self.with_mut_thread_group(|tg| {
            for thread in tg.iter() {
                if thread.tid() != my_tid {
                    thread.sig_manager.lock().set_sigaction(signo, sigaction);
                }
            }
        })
    }
    /// set self's wake up signals
    /// when these signals arrive it should wake itself up
    pub fn set_wake_up_sigs(&self, sigs: SigSet) {
        assert!(self.is_interruptable() || self.is_stopped());
        self.with_mut_sig_manager(|manager| {
            manager.wake_sigs = sigs | SigSet::SIGKILL | SigSet::SIGSTOP
        })
    }
    /// receive function at TCB level
    /// as we may need to wake up a task when wake up signal come
    pub fn recv_sigs(&self, sig: SigInfo) {
        log::debug!("[TCB]: tid {} recv signo {:?}", self.gettid(), sig);
        self.with_mut_sig_manager(|manager| {
            manager.receive(sig);
            self.signal_work.store(true, Ordering::Release);
            if manager.wake_sigs.contain_sig(sig.si_signo)
                && (self.is_interruptable() || self.is_stopped())
            {
                //info!("[TCB]: tid {} has been wake up", self.gettid());
                self.wake();
            } 
            /* else if manager.wake_sigs.contain_sig(sig.si_signo) && self.is_zombie() {
                log::info!("[TCB]: wake up tid {} to finish its handle zombie", self.gettid());
                self.wake();
            } */
        });
    }
    /// Unix has two types of signal: Process level and Thread level
    /// in Process-level, all threads in the same process share the same signal mask
    pub fn recv_sigs_process_level(&self, sig_info: SigInfo) {
        log::debug!("[TCB::recv_sigs_process_level]: tid {} recv signo {} at process level",self.tid(),sig_info.si_signo);
        self.with_mut_thread_group(|tg| {
            // With only this task in the group it is also the fallback
            // recipient of a blocked signal. Keep the normal pending queue.
            if tg.len() == 1 && tg.iter_tid().next() == Some(&self.tid()) {
                self.recv_sigs(sig_info);
                return;
            }
            let mut signal_delivered = false;
            for thread in tg.iter() {
                if thread.sig_manager.lock().blocked_sigs.contain_sig(sig_info.si_signo) {
                    continue;
                }
                thread.recv_sigs(sig_info);
                signal_delivered = true;
                break;
            }
            if !signal_delivered {
                let task = tg.iter().next().unwrap();
                task.recv_sigs(sig_info);
            }
        })
    }

    /// child process notify parent
    /// send SIGCHLD signal to parent
    /// Let a parent know about the death of a child.
    /// TODOS: should closer to linux design; si_code;
    pub fn notify_parent(self: &Arc<Self>) {
        
        let status = self.thread_group.lock().group_exit_code;
        let code = match status & 0x7f {
            0 => SigInfo::CLD_EXITED,
            _ if status & 0x80 != 0 => SigInfo::CLD_DUMPED,
            _ => SigInfo::CLD_KILLED,
        };
        self.notify_parent_event(code);
    }

    pub fn notify_parent_event(self: &Arc<Self>, code: i32) {
        if let Some(parent) = self.parent() {
            if let Some(parent) = parent.upgrade() {
                let waiters = core::mem::take(&mut *parent.child_waiters.lock());
                for waker in waiters.into_values() {
                    waker.wake();
                }
                let no_stop_signal = parent.get_leader().with_sig_manager(|manager| {
                    manager.sig_handler[SIGCHLD].sa.sa_flags & SigActionFlag::SA_NOCLDSTOP.bits() as usize != 0
                });
                if no_stop_signal && matches!(code, SigInfo::CLD_STOPPED | SigInfo::CLD_CONTINUED) {
                    return;
                }
                parent.recv_sigs_process_level(
                    SigInfo { si_signo: SIGCHLD, si_code: code, si_pid: Some(self.pid()) }
                );
            }else {
                log::error!("no parent !");
            }
        }
    }
    
    /// signal manager should check the signal queue
    /// before a task return form kernel to user
    /// and make correspond handle action
    /// if return true, need to restart the system call if it returns SIGINTR
    #[inline(always)]
    pub fn check_and_handle(self: &Arc<Self>, is_intr: bool, old_a0: usize) {
        if self.signal_work.load(Ordering::Acquire) {
            self.handle_pending_signals(is_intr, old_a0);
        }
    }

    #[inline(never)]
    fn handle_pending_signals(self: &Arc<Self>, mut is_intr: bool, old_a0: usize) {
        loop {
            let mut sig_manager = self.sig_manager.lock();
            if let Some(sig) = sig_manager.dequeue_one() {
                let sig_action = sig_manager.sig_handler[sig.si_signo];
                let sa_flags = SigActionFlag::from_bits_truncate(sig_action.sa.sa_flags as u32);
                let from_sigsuspend = sig_manager.saved_sigmask.is_some();
                let trap_cx = self.trap_context.exclusive_access();

                if sa_flags.contains(SigActionFlag::SA_RESTART) && is_intr && !from_sigsuspend {
                    *trap_cx.sepc() -= 4;
                    trap_cx.set_ret_nth(0, old_a0);
                    is_intr = false;
                }

                if sig_action.is_user {
                    if sa_flags.contains(SigActionFlag::SA_RESETHAND)
                        && sig.si_signo != SIGKILL
                        && sig.si_signo != SIGSTOP
                    {
                        let dfl = KSigAction::new(sig.si_signo, false);
                        sig_manager.set_sigaction(sig.si_signo, dfl);
                        self.reset_sigaction_other_threads(sig.si_signo, dfl);
                    }

                    let old_blocked_sigs = sig_manager
                        .saved_sigmask
                        .take()
                        .unwrap_or(sig_manager.blocked_sigs);
                    if !sa_flags.contains(SigActionFlag::SA_NODEFER) {
                        sig_manager.blocked_sigs.add_sig(sig.si_signo);
                    }
                    sig_manager.blocked_sigs |= sig_action.sa.sa_mask[0];
                    sig_manager.blocked_sigs.remove(SigSet::SIGKILL | SigSet::SIGSTOP);

                    // save fx state
                    trap_cx.fx_encounter_signal();

                    // Select normal user stack or alternate signal stack (sigaltstack)
                    let current_sp = *trap_cx.sp();
                    let alt_stack = self.get_signal_stack();
                    let base_sp = match alt_stack {
                        Some(stack)
                            if sa_flags.contains(SigActionFlag::SA_ONSTACK)
                                && !stack.is_disabled()
                                && !stack.on_sig_stack(current_sp) =>
                        {
                            stack.stack_top()
                        }
                        _ => current_sp,
                    };

                    let mut new_sp = (base_sp - size_of::<UContext>()) & !0xf;
                    let mut vm = self.get_vm_space().lock();
                    let Some(dst) = UserPtrRaw::new(new_sp as *mut UContext)
                        .ensure_write(&mut vm)
                    else {
                        drop(vm);
                        drop(sig_manager);
                        log::warn!(
                            "[check_and_handle] invalid signal stack pointer {:#x}, terminating with SIGSEGV",
                            new_sp
                        );
                        core_sig_handler(SIGSEGV as i32);
                        break;
                    };
                    // The frame is 16-byte aligned, writable and pinned by
                    // the VM lock. Fill it in place without copying any kernel
                    // padding to the user. Both ABIs contain only integers.
                    let frame = dst.to_mut();
                    let bytes = unsafe {
                        core::slice::from_raw_parts_mut(
                            core::ptr::from_mut(frame).cast::<u8>(), size_of::<UContext>(),
                        )
                    };
                    // Both architectures write all 32 GPR slots. Clear
                    // the ABI header, padding and FP area, leaving only
                    // this completely overwritten span out of the clear.
                    #[cfg(target_arch = "riscv64")]
                    const GP: usize = core::mem::offset_of!(UContext, uc_mcontext.user_x);
                    #[cfg(target_arch = "loongarch64")]
                    const GP: usize = core::mem::offset_of!(UContext, uc_mcontext.user_r);
                    crate::utils::fast_zero(&mut bytes[..GP]);
                    crate::utils::fast_zero(&mut bytes[GP + size_of::<[usize; 32]>()..]);
                    frame.save_current_context(old_blocked_sigs.bits(), trap_cx);
                    frame.uc_link = sig_manager.top_ucontext();
                    let stack = alt_stack.unwrap_or_else(SigStack::new);
                    frame.uc_stack.ss_sp = stack.ss_sp;
                    frame.uc_stack.ss_flags = stack.ss_flags;
                    frame.uc_stack.ss_size = stack.ss_size;
                    let ucontext_addr = new_sp;
                    sig_manager.push_ucontext(ucontext_addr);
                    self.set_sig_ucontext_ptr(ucontext_addr);

                    // First argument of every signal handler is signo
                    trap_cx.set_arg_nth(0, sig.si_signo);

                    // SA_SIGINFO: void (*sa_sigaction)(int, siginfo_t *, void *ucontext)
                    if sa_flags.contains(SigActionFlag::SA_SIGINFO) {
                        trap_cx.set_arg_nth(2, ucontext_addr);
                        new_sp = (new_sp - size_of::<LinuxSigInfo>()) & !0xf;
                        let Some(dst) = UserPtrRaw::new(new_sp as *mut LinuxSigInfo)
                            .ensure_write(&mut vm)
                        else {
                            drop(vm);
                            drop(sig_manager);
                            core_sig_handler(SIGSEGV as i32);
                            break;
                        };
                        let info = dst.to_mut();
                        *info = LinuxSigInfo::default();
                        info.si_signo = sig.si_signo as _;
                        info.si_code = sig.si_code;
                        info._pad[0] = sig.si_pid.unwrap_or(0) as i32;
                        info._pad[1] = sig.si_pid.unwrap_or(0) as i32;
                        trap_cx.set_arg_nth(1, new_sp);
                    }
                    drop(vm);

                    // Avoid a second, empty dequeue on sigreturn. New signals
                    // set the hint while holding this same manager lock.
                    if sig_manager.pending_sigs.is_empty() && sig_manager.pending_rt_sigs.is_empty() {
                        self.signal_work.store(false, Ordering::Release);
                    }
                    *trap_cx.sepc() = sig_action.sa.sa_handler;
                    *trap_cx.sp() = new_sp;
                    let restorer = if sa_flags.contains(SigActionFlag::SA_RESTORER)
                        && sig_action.sa.sa_restorer != 0
                    {
                        sig_action.sa.sa_restorer
                    } else {
                        sigreturn_trampoline_addr()
                    };
                    *trap_cx.ra() = restorer;
                    // The thread pointer remains live in trap_cx throughout delivery.

                    break;
                } else {
                    drop(sig_manager);
                    let handler = unsafe {
                        core::mem::transmute::<*const (), SigHandler>(
                            sig_action.sa.sa_handler as *const (),
                        )
                    };
                    handler(sig.si_signo as i32);
                    if self.is_zombie() || self.is_stopped() {
                        break;
                    }
                }
            } else {
                // Blocked signals must be reconsidered after a later mask change.
                // The same lock serializes clearing the hint and new arrivals.
                if sig_manager.pending_sigs.is_empty()
                    && sig_manager.pending_rt_sigs.values().all(|queue| queue.is_empty())
                {
                    self.signal_work.store(false, Ordering::Release);
                }
                if let Some(saved) = sig_manager.saved_sigmask.take() {
                    sig_manager.blocked_sigs = saved;
                    sig_manager.wake_sigs = !saved;
                }
                break;
            }
        }
    }

    pub fn set_signal_stack(&self, ss: Option<SigStack>) {
        *self.sig_stack.lock() = ss
    }

    pub fn get_signal_stack(&self) -> Option<SigStack> {
        *self.sig_stack.lock()
    }
}

/// the future that check if recv expect signal
pub struct IntrBySignalFuture {
    /// the task needed to check
    pub task: Arc<TaskControlBlock>,
    /// current signal mask
    pub mask: SigSet,
}

impl Future for IntrBySignalFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        let has_signal = self.task.sig_manager.lock().check_pending_flag(!self.mask);
        if has_signal {
            log::debug!("[IntrBySignalFuture] received interrupt signal");
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}
