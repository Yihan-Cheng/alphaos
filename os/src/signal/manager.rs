// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! signal manager
//! every process & thread have a signal manager
//! it is responsible for receving signal and check and handle them

use core::arch::global_asm;
use alloc::sync::Arc;

use alloc::{collections::{btree_map::BTreeMap, vec_deque::VecDeque}, vec::Vec};
use hal::{addr::VirtAddr, signal::*};
use crate::mm::vm::{KernVmSpaceHal, UserVmSpaceHal};
use log::*;
use crate::processor::processor::{current_task,current_trap_cx};

use super::{action::KSigAction, get_default_handler, ign_sig_handler, SigInfo, SigSet, SIGCHLD, SIGKILL, SIGRTMAX, SIGRTMIN, SIGSTOP};

pub struct SigManager {
    /// Pending standard signals
    // One standard signal needs no heap storage. If a second distinct
    // signal arrives, move both into the FIFO to preserve arrival order.
    single: Option<SigInfo>,
    pending_sigs: VecDeque<SigInfo>,
    /// Pending real-time signals
    /// low-numbered signals have highest priority.
    /// Multiple instances of real-time signals can be queued
    pub pending_rt_sigs: BTreeMap<usize, VecDeque<SigInfo>>,
    /// bitmap to avoid dup standard signal
    pub bitmap: SigSet,
    /// Blocked signals
    pub blocked_sigs: SigSet,
    /// Signal handler for every signal
    pub sig_handler: Arc<[KSigAction; SIGRTMAX + 1]>,
    ignored: SigSet,
    // Only non-ignored actions installed since the last exec need to
    // be reset. This includes SIG_DFL with non-default flags or mask.
    reset_on_exec_mask: SigSet,
    /// Wake up signals
    pub wake_sigs: SigSet,
    /// LIFO stack of active user-space UContext pointers for nested signal frames
    // Signal frames normally have depth one. Retain ancestors only when
    // handlers actually nest, with the same top/uc_link semantics.
    current_frame: usize,
    ucontext_stack: Vec<usize>,
    /// Saved signal mask from rt_sigsuspend to be placed into ucontext.uc_sigmask
    pub saved_sigmask: Option<SigSet>,
    /// Whether userspace passes k_sigaction with SA_RESTORER field (RISC-V64 musl vs glibc)
    pub uses_sa_restorer: bool,
}

impl SigManager {
    /// create a new signal manager
    pub fn new() -> Self {
        let sig_handler = Arc::new(core::array::from_fn(|signo| KSigAction::new(signo, false)));
        Self {
            ignored: Self::ignored_mask(&sig_handler),
            reset_on_exec_mask: SigSet::empty(),
            single: None,
            pending_sigs: VecDeque::new(),
            pending_rt_sigs: BTreeMap::new(),
            bitmap: SigSet::empty(),
            blocked_sigs: SigSet::empty(),
            sig_handler,
            wake_sigs: !SigSet::empty(),
            current_frame: 0,
            ucontext_stack: Vec::new(),
            saved_sigmask: None,
            uses_sa_restorer: false,
        }
    }
    pub fn from_another(sig_manager: &SigManager) -> Self {
        // Inherit signal dispositions and blocked signal mask; clear pending signals
        Self {
            single: None,
            pending_sigs: VecDeque::new(),
            pending_rt_sigs: BTreeMap::new(),
            bitmap: SigSet::empty(),
            blocked_sigs: sig_manager.blocked_sigs,
            sig_handler: Arc::clone(&sig_manager.sig_handler),
            ignored: sig_manager.ignored,
            reset_on_exec_mask: sig_manager.reset_on_exec_mask,
            wake_sigs: !sig_manager.blocked_sigs,
            current_frame: 0,
            ucontext_stack: Vec::new(),
            saved_sigmask: None,
            uses_sa_restorer: sig_manager.uses_sa_restorer,
        }
    }
    /// signal manager receive a new signal
    /// according to linux manual, a process will only receive
    /// the information associated with the first instance of the signal.
    #[inline]
    pub fn receive(&mut self, signo_info: SigInfo) {
        let signo = signo_info.si_signo;
        if signo == 0 || signo > SIGRTMAX {
            return;
        }
        if signo < SIGRTMIN {
            if !self.bitmap.contain_sig(signo) {
                self.bitmap.add_sig(signo);
                if self.single.is_none() && self.pending_sigs.is_empty() {
                    self.single = Some(signo_info);
                } else {
                    self.enqueue_additional(signo_info);
                }
            }
        } else {
            self.enqueue_additional(signo_info);
        }
    }

    #[inline(never)]
    fn enqueue_additional(&mut self, info: SigInfo) {
        if info.si_signo >= SIGRTMIN {
            self.pending_rt_sigs.entry(info.si_signo).or_default().push_back(info);
        } else {
            if let Some(first) = self.single.take() {
                self.pending_sigs.push_back(first);
            }
            self.pending_sigs.push_back(info);
        }
    }

    /// Real-time queues keep their allocation after the last dequeue.
    /// Their presence alone must not force another delivery pass.
    #[inline]
    pub fn has_pending(&self) -> bool {
        !self.bitmap.is_empty() || (!self.pending_rt_sigs.is_empty()
            && self.pending_rt_sigs.values().any(|queue| !queue.is_empty()))
    }

    /// return all pending signals
    pub fn pending_sigs(&self) -> SigSet {
        let mut ret = self.bitmap;
        for (&signo, queue) in self.pending_rt_sigs.iter() {
            if !queue.is_empty() {
                ret.add_sig(signo);
            }
        }
        ret
    }

    /// check if there is any expected SigInfo in the pending_sigs
    /// if found, return the first match (peek)
    pub fn check_pending(&mut self, expected: SigSet) -> Option<SigInfo> {
        let x = self.bitmap & expected;
        if x.is_empty() {
            // no expected standard signal found
            // check real-time signals
            for (&signo, queue) in self.pending_rt_sigs.iter() {
                if expected.contain_sig(signo) && !queue.is_empty() {
                    return queue.front().cloned()
                }
            }
            return None;
        }
        if self.single.is_some() {
            return self.single;
        }
        for i in 0..self.pending_sigs.len() {
            if x.contain_sig(self.pending_sigs[i].si_signo) {
                return Some(self.pending_sigs[i]);
            }
        }
        log::warn!("[SigManager] check_pending failed, should not happen");
        None
    }

    /// bool flag to check if there is any pending signal expected
    /// if exist, return true
    pub fn check_pending_flag(&self, expected: SigSet) -> bool {
        let x = self.bitmap & expected;
        if x.is_empty() {
            for (&signo, queue) in self.pending_rt_sigs.iter() {
                if expected.contain_sig(signo) && !queue.is_empty() {
                    return true
                }
            }
            return false
        }
        true
    }

    /// return the signal sets that actions are defined by user
    pub fn user_define_sets(&self) -> SigSet {
        let mut ret = SigSet::empty();
        for i in 1..self.sig_handler.len() {
            if self.sig_handler[i].is_user {
                ret.add_sig(i);
            }
        }
        ret
    }

    /// return the signal sets whose current disposition is ignore (SIG_IGN or default ignore)
    pub fn ignored_sets(&self) -> SigSet {
        self.ignored
    }

    fn is_ignored(signo: usize, action: &KSigAction) -> bool {
        !action.is_user && (signo == SIGCHLD
            || action.sa.sa_handler == ign_sig_handler as *const () as usize)
    }

    fn ignored_mask(actions: &[KSigAction; SIGRTMAX + 1]) -> SigSet {
        let mut mask = SigSet::empty();
        for (signo, action) in actions.iter().enumerate().skip(1) {
            if Self::is_ignored(signo, action) {
                mask.add_sig(signo);
            }
        }
        mask
    }

    /// signal manager set signal action
    pub fn set_sigaction(&mut self, signo: usize, sigaction: KSigAction) {
        if signo == SIGSTOP || signo == SIGKILL {
            warn!("SIGKILL or SIGSTOP cannot be caught or ignored");
            return;
        }
        if signo <= SIGRTMAX {
            if (sigaction.sa.sa_flags as u32 & super::SigActionFlag::SA_RESTORER.bits()) != 0 {
                self.uses_sa_restorer = true;
            }
            // Installing the same action after fork should not clone
            // the entire shared table. Keep restorer ABI tracking above.
            if self.sig_handler[signo] == sigaction { return; }
            if signo != 0 {
                if sigaction.sa.sa_handler == ign_sig_handler as *const () as usize {
                    self.reset_on_exec_mask.remove_sig(signo);
                } else {
                    self.reset_on_exec_mask.add_sig(signo);
                }
                if Self::is_ignored(signo, &sigaction) {
                    self.ignored.add_sig(signo);
                } else {
                    self.ignored.remove_sig(signo);
                }
            }
            Arc::make_mut(&mut self.sig_handler)[signo] = sigaction;
        }
    }

    /// Push a user UContext pointer onto the per-thread signal frame stack
    #[inline(always)]
    pub fn push_ucontext(&mut self, ucontext_ptr: usize) {
        if self.current_frame != 0 {
            self.save_parent_frame();
        }
        self.current_frame = ucontext_ptr;
    }

    // Keep Vec growth and its register spills off the non-nested path.
    #[cold]
    #[inline(never)]
    fn save_parent_frame(&mut self) {
        self.ucontext_stack.push(self.current_frame);
    }

    /// Pop the latest user UContext pointer from the per-thread signal frame stack
    pub fn pop_ucontext(&mut self) -> Option<usize> {
        if self.current_frame == 0 { return None; }
        let prev = self.ucontext_stack.pop().unwrap_or(0);
        Some(core::mem::replace(&mut self.current_frame, prev))
    }

    /// Peek the current top UContext pointer (used for uc_link chaining)
    pub fn top_ucontext(&self) -> usize {
        self.current_frame
    }

    /// dequeue a pending signal to handle
    /// called by `check_and_handle`
    #[inline]
    pub fn dequeue_one(&mut self) -> Option<SigInfo> {
        // If both standard and real-time signals are pending for a process,
        // Chronix, like many other implementations, gives priority to standard signals
        // stage1: check standard signals
        if let Some(sig) = self.single {
            if sig.si_signo == SIGKILL || sig.si_signo == SIGSTOP
                || !self.blocked_sigs.contain_sig(sig.si_signo)
            {
                self.bitmap.remove_sig(sig.si_signo);
                self.single = None;
                return Some(sig);
            }
            // Blocked standard signals must not starve realtime signals.
        }
        if self.pending_sigs.is_empty() && self.pending_rt_sigs.is_empty() {
            return None;
        }
        self.dequeue_queued()
    }

    // Keep queue rotation and tree iteration out of the single-signal path.
    #[inline(never)]
    fn dequeue_queued(&mut self) -> Option<SigInfo> {
        let len = self.pending_sigs.len();
        let mut cnt = 0usize;
        while cnt < len {
            let sig = self.pending_sigs.pop_front().unwrap();
            cnt += 1;
            if sig.si_signo != SIGKILL && sig.si_signo != SIGSTOP && self.blocked_sigs.contain_sig(sig.si_signo) {
                // cannot handle currently, push back to wait for unblock
                self.pending_sigs.push_back(sig);
                continue;
            }
            self.bitmap.remove_sig(sig.si_signo);
            log::debug!("[SigManager] dequeue standard signal {:?}", sig);
            return Some(sig);
        }
        assert!(cnt == len);
        // stage2: check real-time signals
        for (&signo, queue) in self.pending_rt_sigs.iter_mut() {
            assert!(signo >= SIGRTMIN);
            assert!(signo <= SIGRTMAX);
            if self.blocked_sigs.contain_sig(signo) {
                continue;
            }
            if let Some(sig) = queue.pop_front() {
                log::debug!("[SigManager] dequeue real-time signal {:?}, current queue len {}", sig, queue.len());
                return Some(sig);
            }
        }
        log::debug!("[SigManager] no signals to be handled");
        None
    }

    /// dequeue a signal in the expected sigset
    pub fn dequeue_expected_one(&mut self, expected: SigSet) -> Option<SigInfo> {
        let x = self.bitmap & expected;
        if x.is_empty() {
            for (&signo, queue) in self.pending_rt_sigs.iter_mut() {
                if expected.contain_sig(signo) && !queue.is_empty() {
                    return queue.pop_front()
                }
            }
            log::warn!("[SigManager] no expected signals, expected: {:?}", expected);
            return None;
        }
        if let Some(sig) = self.single.take() {
            // x is nonempty and the singleton is the only standard signal.
            self.bitmap.remove_sig(sig.si_signo);
            return Some(sig);
        }
        for i in 0..self.pending_sigs.len() {
            let sig = self.pending_sigs[i];
            if x.contain_sig(sig.si_signo) {
                self.bitmap.remove_sig(sig.si_signo);
                return self.pending_sigs.remove(i);
            }
        }
        log::warn!("[SigManager] dequeue_expected failed, should not happen");
        None
    }
    
    /// exec and CLONE_CLEAR_SIGHAND both restore caught signals to
    /// their defaults. Keep explicit SIG_IGN, the blocked set and the
    /// signal ABI. Fork already initialized a separate empty frame stack.
    pub(crate) fn reset_caught_actions(&mut self) {
        // 1. Signal dispositions
        // During an execve(2), the dispositions of handled
        // signals are reset to the default; the dispositions of ignored
        // signals are left unchanged.
        // The initial table consists entirely of defaults. A fork/exec
        // with no replaced actions can keep sharing it, without forcing
        // a 65-entry copy or rescanning the ignored set.
        let mut pending = self.reset_on_exec_mask.bits();
        if pending != 0 {
            let actions = Arc::make_mut(&mut self.sig_handler);
            while pending != 0 {
                let signo = pending.trailing_zeros() as usize + 1;
                pending &= pending - 1;
                let default = KSigAction::new(signo, false);
                actions[signo] = default;
                if Self::is_ignored(signo, &default) {
                    self.ignored.add_sig(signo);
                } else {
                    self.ignored.remove_sig(signo);
                }
            }
            self.reset_on_exec_mask = SigSet::empty();
        }
    }

    /// reset the signal manager
    /// see https://man7.org/linux/man-pages/man7/signal.7.html
    pub fn reset_on_exec(&mut self) {
        self.reset_caught_actions();
        self.current_frame = 0;
        self.ucontext_stack.clear();
        self.saved_sigmask = None;
        self.uses_sa_restorer = false;
        // 2. Signal mask and pending signals
        // the signal mask is preserved across execve(2).
        // the pending signal set is preserved across an execve(2).
    }

    pub fn get_sigmask(&self) -> SigSet {
        self.blocked_sigs
    }

    pub fn set_sigmask(&mut self, mask: SigSet) {
        // cannot block stop and kill
        let mut sigmask = mask;
        sigmask.remove(SigSet::SIGSTOP | SigSet::SIGKILL);
        self.blocked_sigs = sigmask;
        self.wake_sigs = !sigmask;
    }
}
