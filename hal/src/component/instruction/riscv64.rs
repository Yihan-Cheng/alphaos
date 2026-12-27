// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use core::arch::asm;

use riscv::register;

use crate::{constant::{Constant, ConstantsHal}, println};

use super::{Instruction, InstructionHal};

impl InstructionHal for Instruction {
    unsafe fn tlb_flush_addr(vaddr: usize) {
        riscv::asm::sfence_vma(0, vaddr);
    }

    unsafe fn tlb_flush_asid(asid: usize) {
        asm!("sfence.vma zero, {}", in(reg) asid, options(nostack));
    }

    unsafe fn tlb_flush_all() {
        riscv::asm::sfence_vma_all();
    }

    #[inline]
    unsafe fn enable_interrupt() {
        register::sstatus::set_sie();
    }

    #[inline]
    unsafe fn disable_interrupt() {
        register::sstatus::clear_sie();
    }

    #[inline]
    unsafe fn is_interrupt_enabled() -> bool {
        register::sstatus::read().sie()
    }

    unsafe fn enable_timer_interrupt() {
        register::sie::set_stimer();
    }
    unsafe fn enable_external_interrupt() {
        register::sie::set_sext();
    } 
    #[inline(always)]
    unsafe fn clear_sum() {
        // SUM stays persistently enabled in S-mode (set at boot in trap::init);
        // U-mode ignores SUM, avoiding 2-4 sstatus CSR writes per syscall/switch.
    }

    #[inline(always)]
    unsafe fn set_sum() {
        // Persistent SUM=1 set at boot.
    }

    unsafe fn shutdown(failure: bool) -> !{
        use sbi_rt::{system_reset, NoReason, Shutdown, SystemFailure};
        println!("[CINPHAL] system shutdown, failure: {}", failure);
        if !failure {
            system_reset(Shutdown, NoReason);
        } else {
            system_reset(Shutdown, SystemFailure);
        }
        unreachable!()
    }

    fn hart_start(hartid: usize, opaque: usize) {
        sbi_rt::hart_start(hartid, Constant::KERNEL_ENTRY_PA, opaque);
    }
    
    #[inline(always)]
    fn set_tp(hartid: usize) {
        unsafe {
            asm!(
                "mv tp, {}",
                in(reg) hartid,
             )
        }
    }
    
    #[inline(always)]
    fn get_tp() -> usize {
        let tp: usize;
        unsafe {
            asm!(
                "mv {}, tp",
                out(reg) tp,
            );
        }
        tp
    }
    
    #[inline(always)]
    fn set_float_status_clean() {
        // trap_return immediately restores trap_cx.sstatus via csrw sstatus, t0,
        // so writing sstatus.FS here was a redundant QEMU-TB-breaking CSR write.
    }
}