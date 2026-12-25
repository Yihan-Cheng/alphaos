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
    pub pending_sigs: VecDeque<SigInfo>,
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
    /// Wake up signals
    pub wake_sigs: SigSet,
    /// LIFO stack of active user-space UContext pointers for nested signal frames
    pub ucontext_stack: Vec<usize>,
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
            pending_sigs: VecDeque::new(),
            pending_rt_sigs: BTreeMap::new(),
            bitmap: SigSet::empty(),
            blocked_sigs: SigSet::empty(),
            sig_handler,
            wake_sigs: !SigSet::empty(),
            ucontext_stack: Vec::new(),
            saved_sigmask: None,
            uses_sa_restorer: false,
        }
    }
    pub fn from_another(sig_manager: &SigManager) -> Self {
        // Inherit signal dispositions and blocked signal mask; clear pending signals
        Self {
            pending_sigs: VecDeque::new(),
            pending_rt_sigs: BTreeMap::new(),
            bitmap: SigSet::empty(),
            blocked_sigs: sig_manager.blocked_sigs,
            sig_handler: Arc::clone(&sig_manager.sig_handler),
            ignored: sig_manager.ignored,
            wake_sigs: !sig_manager.blocked_sigs,
            ucontext_stack: Vec::new(),
            saved_sigmask: None,
            uses_sa_restorer: sig_manager.uses_sa_restorer,
        }
    }
    /// signal manager receive a new signal
    /// according to linux manual, a process will only receive
    /// the information associated with the first instance of the signal.
    pub fn receive(&mut self, signo_info: SigInfo) {
        let signo = signo_info.si_signo;
        if signo == 0 || signo > SIGRTMAX {
            return;
        }
        if signo < SIGRTMIN {
            if !self.bitmap.contain_sig(signo) {
                self.bitmap.add_sig(signo);
                self.pending_sigs.push_back(signo_info);
            }
        } else {
            self.pending_rt_sigs
                .entry(signo)
                .or_insert_with(VecDeque::new)
                .push_back(signo_info);
        }
    }

    /// return all pending signals
    pub fn pending_sigs(&self) -> SigSet {
        let mut ret = SigSet::empty();
        for i in 0..self.pending_sigs.len() {
            ret.add_sig(self.pending_sigs[i].si_signo);
        }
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
    pub fn push_ucontext(&mut self, ucontext_ptr: usize) {
        self.ucontext_stack.push(ucontext_ptr);
    }

    /// Pop the latest user UContext pointer from the per-thread signal frame stack
    pub fn pop_ucontext(&mut self) -> Option<usize> {
        self.ucontext_stack.pop()
    }

    /// Peek the current top UContext pointer (used for uc_link chaining)
    pub fn top_ucontext(&self) -> usize {
        self.ucontext_stack.last().copied().unwrap_or(0)
    }

    /// dequeue a pending signal to handle
    /// called by `check_and_handle`
    pub fn dequeue_one(&mut self) -> Option<SigInfo> {
        // If both standard and real-time signals are pending for a process,
        // Chronix, like many other implementations, gives priority to standard signals
        // stage1: check standard signals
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
    
    /// reset the signal manager
    /// see https://man7.org/linux/man-pages/man7/signal.7.html
    pub fn reset_on_exec(&mut self) {
        // 1. Signal dispositions
        // During an execve(2), the dispositions of handled
        // signals are reset to the default; the dispositions of ignored
        // signals are left unchanged.
        let actions = Arc::make_mut(&mut self.sig_handler);
        for signo in 1..=SIGRTMAX {
            let old_action = actions[signo];
            if old_action.sa.sa_handler == ign_sig_handler as *const() as usize {
                // handler is ignore, 2 cases
                // 1. default handler is IGN
                // 2. default handler is not IGN, but explictly set to SIG_IGN
                // for both case, left unchanged
                continue;
            } else {
                let new_action = KSigAction::new(signo, false);
                actions[signo] = new_action;
            }
        }
        self.ignored = Self::ignored_mask(actions);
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
