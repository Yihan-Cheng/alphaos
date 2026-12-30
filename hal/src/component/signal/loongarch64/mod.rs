// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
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

// Linux loongarch sigcontext extension: 16-byte header, 32 FPRs,
// FCC and FCSR, padded to 16 bytes. Zeroed trailing header ends the list.
const FPU_HEADER: usize = (288usize << 32) | 0x46505501;

impl UContextHal for UContext {
    #[inline]
    unsafe fn save_current_context(&mut self, old_blocked_sigs: usize, cx: &TrapContext) {
        // The caller initialized the header. Initialize every machine word,
        // including unused extension slots, without clearing registers twice.
        self.uc_sigmask = old_blocked_sigs;
        self.uc_mcontext.sc_pc = cx.era;
        super::copy_registers(&mut self.uc_mcontext.user_r, &cx.r);
        self.uc_mcontext._pad = 0;
        let fx = &cx.user_fx;
        if fx.signal_dirty != 0 {
            self.uc_mcontext.sc_flags = 1;
            let state = &mut self.uc_mcontext.fpstate;
            state[0] = FPU_HEADER;
            state[1] = 0;
            // Live registers already belong to this thread. Spill them
            // straight into its frame. Keep need_save set so a nested
            // signal, fork or context switch still saves the latest state.
            if fx.need_save != 0 {
                use loongArch64::register::euen;
                let enabled = euen::read().fpe();
                if !enabled { euen::set_fpe(true); }
                state[35] = 0; // FCSR is only 32 bits.
                unsafe { crate::trap::FloatContext::spill_fp::<true>(state.as_mut_ptr().add(2).cast()) }
                if !enabled { euen::set_fpe(false); }
            } else {
                // Register images are 64-bit words on both targets. Preserve
                // every bit, including NaN payloads, without a temporary array.
                super::copy_registers((&mut state[2..34]).try_into().unwrap(), unsafe {
                    &*core::ptr::from_ref(&fx.f).cast::<[usize; 32]>()
                });
                state[34] = fx.fcc as usize;
                state[35] = fx.fcsr as usize;
            }
            super::clear_words::<28>((&mut state[36..]).try_into().unwrap());
        } else {
            self.uc_mcontext.sc_flags = 0;
            super::clear_words(&mut self.uc_mcontext.fpstate);
        }
    }
    #[inline]
    unsafe fn restore_old_context(&self, cx: &mut TrapContext) {
        cx.era = self.uc_mcontext.sc_pc;
        super::copy_registers(&mut cx.r, &self.uc_mcontext.user_r);
        let state = &self.uc_mcontext.fpstate;
        let fx = &mut cx.user_fx;
        if self.uc_mcontext.sc_flags & 1 != 0 && state[0] == FPU_HEADER {
            // An inactive FPU must use the lazy kernel image. A handler
            // can edit every saved word, even when it never used FP.
            if fx.need_save != 0 && loongArch64::register::euen::read().fpe() {
                unsafe { crate::trap::FloatContext::reload_fp::<true>(state.as_ptr().add(2).cast()) }
                fx.need_restore = 0;
                fx.signal_dirty = 1;
                return;
            }
            // f64 accepts every bit pattern. Both arrays have the
            // same alignment and length as the saved 32-register image.
            super::copy_registers(
                unsafe { &mut *core::ptr::from_mut(&mut fx.f).cast::<[usize; 32]>() },
                state[2..34].try_into().unwrap(),
            );
            fx.fcc = state[34] as u64;
            fx.fcsr = state[35] as u32;
            fx.signal_dirty = 1;
        } else if fx.signal_dirty != 0 {
            // Only the handler used FP. Discard its state on return.
            *fx = <_ as crate::trap::FloatContextHal>::new();
        } else {
            return;
        }
        fx.need_save = 0;
        fx.need_restore = 1;
    }
}

pub fn sigreturn_trampoline_addr() -> usize {
    VirtAddr::from(Constant::SIGRET_TRAMPOLINE_BOTTOM).0
}