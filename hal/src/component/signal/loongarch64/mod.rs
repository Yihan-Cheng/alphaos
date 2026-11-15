//! riscv implement for signal HAL

///// signal context

use super::UContextHal;
use crate::{addr::VirtAddr, constant::{Constant, ConstantsHal}, trap::TrapContext};

core::arch::global_asm!(include_str!("trampoline.S"));

#[derive(Clone, Copy, Debug)]
#[repr(C)]
/// machine state
pub struct MContext {
    pub sc_pc: usize,
    pub user_r: [usize; 32],
    pub sc_flags: u32,
    pub _pad: u32,
    pub fpstate: [usize; 64],
}

impl MContext  {
    pub fn get_tp(&self) -> usize {
        self.user_r[2]
    }
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
/// UContext: 
pub struct UContext {
    /// flags
    pub uc_flags: usize,
    /// when return from this UContext
    /// use the pointed UContext to restore
    pub uc_link: usize,
    /// the SigStack current context using
    pub uc_stack: SigStack,
    /// the current context block list: SigSet
    pub uc_sigmask: usize,
    /// align to the call standard (128 bytes total for sigset_t)
    pub uc_sig: [usize; 15],
    /// pad to 16-byte alignment before uc_mcontext (matching musl/uapi long __uc_pad)
    pub __uc_pad: usize,
    /// save machine state
    pub uc_mcontext: MContext, 
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
/// signal stack
pub struct SigStack {
    /// base address of stack
    pub ss_sp: usize,
    /// flags
    pub ss_flags: i32,
    /// stack size (num of bytes)
    pub ss_size: usize,
}

impl SigStack {
    pub const SS_ONSTACK: i32 = 1;
    pub const SS_DISABLE: i32 = 2;
    pub const MINSIGSTKSZ: usize = 4096;

    pub fn new() -> Self {
        Self {
            ss_sp: 0,
            ss_flags: Self::SS_DISABLE,
            ss_size: 0,
        }
    }

    pub fn is_disabled(&self) -> bool {
        (self.ss_flags & Self::SS_DISABLE) != 0 || self.ss_size == 0
    }

    pub fn on_sig_stack(&self, sp: usize) -> bool {
        !self.is_disabled() && sp >= self.ss_sp && sp < self.ss_sp.saturating_add(self.ss_size)
    }

    pub fn stack_top(&self) -> usize {
        self.ss_sp.saturating_add(self.ss_size) & !0xf
    }
}

impl UContextHal for UContext {
    fn save_current_context(old_blocked_sigs: usize, cx: &TrapContext) -> Self {
        let uc_stack = SigStack::new();
        Self {
            uc_flags: 0,
            uc_link: 0,
            uc_stack,
            uc_sigmask: old_blocked_sigs,
            uc_sig: [0; 15],
            __uc_pad: 0,
            uc_mcontext: MContext {
                sc_pc: cx.era,
                user_r: cx.r,
                sc_flags: 0,
                _pad: 0,
                fpstate: [0; 64],
            },
        }
    }
    fn restore_old_context(&self, cx: &mut TrapContext) {
        cx.era = self.uc_mcontext.sc_pc;
        cx.r = self.uc_mcontext.user_r;
    }
}

pub fn sigreturn_trampoline_addr() -> usize {
    VirtAddr::from(Constant::SIGRET_TRAMPOLINE_BOTTOM).0
}