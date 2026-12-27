// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! riscv implement for signal HAL

///// signal context

use super::UContextHal;
use crate::{constant::{Constant, ConstantsHal}, trap::TrapContext};

core::arch::global_asm!(include_str!("trampoline.S"));

#[derive(Clone, Copy, Debug)]
#[repr(C)]
/// machine state
pub struct MContext {
    pub user_x: [usize; 32],
    pub fpstate: [usize; 66],
}

impl MContext  {
    pub fn get_tp(&self) -> usize {
        self.user_x[4]
    }
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
/// UContext: 
pub struct UContext {
    /// (todos) some flags?
    pub uc_flags: usize,
    /// when return from this UContext
    /// use the pointed UContext to restore
    pub uc_link: usize,
    /// the SigStack current context using
    pub uc_stack: SigStack,
    /// the current context block list: SigSet
    pub uc_sigmask: usize,
    /// align to the call standard: 128 bytes total for sigset_t (16 * 8)
    pub uc_sig: [usize; 15],
    /// pad to 16-byte alignment before uc_mcontext (matching Linux/musl riscv64 mcontext_t align(16))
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
    pub const MINSIGSTKSZ: usize = 2048;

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
    #[inline]
    unsafe fn save_current_context(&mut self, old_blocked_sigs: usize, cx: &TrapContext) {
        // The caller initialized the header. Initialize every machine word,
        // including unused extension slots, without clearing registers twice.
        self.uc_sigmask = old_blocked_sigs;
        super::copy_registers(&mut self.uc_mcontext.user_x, &cx.x);
        self.uc_mcontext.user_x[0] = cx.sepc;
        let fx = &cx.user_fx;
        if fx.signal_dirty != 0 {
            let state = &mut self.uc_mcontext.fpstate;
            // Live registers already belong to this thread. Spill them
            // straight into its frame. Keep need_save set so a nested
            // signal, fork or context switch still saves the latest state.
            if fx.need_save != 0 {
                state[32] = 0; // FCSR is only 32 bits.
                unsafe { crate::trap::FloatContext::spill_fp(state.as_mut_ptr().cast()) }
            } else {
                // Register images are 64-bit words on both targets. Preserve
                // every bit, including NaN payloads, without a temporary array.
                super::copy_registers((&mut state[0..32]).try_into().unwrap(), unsafe {
                    &*core::ptr::from_ref(&fx.fx).cast::<[usize; 32]>()
                });
                state[32] = fx.fcsr as usize;
            }
            super::clear_words::<33>((&mut state[33..]).try_into().unwrap());
        } else {
            super::clear_words(&mut self.uc_mcontext.fpstate);
        }
    }
    #[inline]
    unsafe fn restore_old_context(&self, cx: &mut TrapContext) {
        cx.sepc = self.uc_mcontext.user_x[0];
        super::copy_registers(&mut cx.x, &self.uc_mcontext.user_x);
        let state = &self.uc_mcontext.fpstate;
        let fx = &mut cx.user_fx;
        // Restore the actual (possibly edited) frame. Keep the live
        // registers dirty until fork, switch-out or another signal.
        if fx.need_save != 0 {
            unsafe { crate::trap::FloatContext::reload_fp(state.as_ptr().cast()) }
            fx.need_restore = 0;
            fx.signal_dirty = 1;
            return;
        }
        // f64 accepts every bit pattern. Both arrays have the
        // same alignment and length as the saved 32-register image.
        super::copy_registers(
            unsafe { &mut *core::ptr::from_mut(&mut fx.fx).cast::<[usize; 32]>() },
            state[0..32].try_into().unwrap(),
        );
        fx.fcsr = state[32] as u32;
        fx.need_save = 0;
        fx.need_restore = 1;
        fx.signal_dirty = 1;
    }
}
 
pub fn sigreturn_trampoline_addr() -> usize {
    Constant::SIGRET_TRAMPOLINE_BOTTOM
}