//! signal action

use super::*;

#[derive(Debug, Clone, Copy)]
#[repr(C)]
/// Canonical internal signal action representation
pub struct SigAction {
    /// sa_handler specifies the action to be associated with signum
    pub sa_handler: usize,
    /// sa_flags specifies a set of flags which modify the behavior of the signal.
    pub sa_flags: usize,
    /// Optional signal trampoline address when SA_RESTORER is present.
    pub sa_restorer: usize,
    /// sa_mask specifies a mask of signals which should be blocked
    pub sa_mask: [SigSet; 1],
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
/// 24-byte kernel sigaction ABI layout without `sa_restorer` (asm-generic / LoongArch64 / RISC-V64 glibc)
pub struct KernelSigActionNoRestorer {
    pub sa_handler: usize,
    pub sa_flags: usize,
    pub sa_mask: [SigSet; 1],
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
/// 32-byte kernel sigaction ABI layout with `sa_restorer` (RISC-V64 musl `k_sigaction`)
pub struct KernelSigActionWithRestorer {
    pub sa_handler: usize,
    pub sa_flags: usize,
    pub sa_restorer: usize,
    pub sa_mask: [SigSet; 1],
}

bitflags! {
    /// sa_flags:
    pub struct SigActionFlag : u32 {
        /// If signum is SIGCHLD, do not receive notification when
        /// child processes stop
        const SA_NOCLDSTOP = 1;
        /// If signum is SIGCHLD, do not transform children into
        /// zombies when they terminate. 
        const SA_NOCLDWAIT = 2;
        /// The signal handler takes three arguments, not one.
        const SA_SIGINFO = 4;
        /// Call the signal handler on an alternate signal stack
        /// provided by sigaltstack(2).
        const SA_ONSTACK = 0x08000000;
        /// Provide behavior compatible with BSD signal semantics by
        /// making certain system calls restartable across signals.
        const SA_RESTART = 0x10000000;
        /// Do not add the signal to the thread's signal mask while the
        /// handler is executing, unless the signal is specified in
        /// act.sa_mask. 
        const SA_NODEFER = 0x40000000;
        /// Restore the signal action to the default upon entry to the
        /// signal handler.
        const SA_RESETHAND = 0x80000000;
        /// Not intended for application use.  This flag is used by C
        /// libraries to indicate that the sa_restorer field contains
        /// the address of a "signal trampoline".
        const SA_RESTORER = 0x04000000;
    }
}

/// Keep the ABI disposition intact, including the distinction between
/// SIG_IGN and a default action that ignores the signal. Kernel function
/// addresses are not stable identifiers across codegen units.
#[derive(Debug, Clone, Copy)]
pub struct KSigAction {
    pub sa: SigAction,
}

impl KSigAction {
    pub fn is_user(&self) -> bool {
        !matches!(self.sa.sa_handler, SIG_DFL | SIG_IGN)
    }

    pub fn is_ignored(&self, signo: usize) -> bool {
        self.sa.sa_handler == SIG_IGN
            || (self.sa.sa_handler == SIG_DFL && get_default_handler(signo).is_none())
    }
}

impl Default for KSigAction {
    fn default() -> Self {
        Self {
            sa: SigAction {
                sa_handler: SIG_DFL,
                sa_mask: [SigSet::empty(); 1],
                sa_flags: 0,
                sa_restorer: 0,
            },
        }
    }
}
