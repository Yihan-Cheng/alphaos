// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use loongArch64::register::{self, ecfg::LineBasedInterrupt};

use crate::{constant::{Constant, ConstantsHal}, println, trap::FP_ACTIVE};

const POWEROFF_REG_MMIO: usize = 0x8000_0000_100e_001c;
const POWEROFF_VALUE: u8 = 0x34;


use super::{Instruction, InstructionHal};

impl Instruction {
    /// Publish a run of PTE updates with one barrier. Each INVTLB still
    /// covers both halves of its pair, including a cached invalid sibling.
    #[inline]
    pub unsafe fn invalidate_pairs(first: usize, end: usize) {
        let asid = register::asid::read().asid();
        core::arch::asm!("dbar 0", options(nostack));
        for vpn in ((first & !1)..end).step_by(2) {
            core::arch::asm!("invtlb 0x5, {asid}, {addr}",
                asid = in(reg) asid, addr = in(reg) vpn << 12, options(nostack));
        }
    }
}

impl InstructionHal for Instruction {
    unsafe fn tlb_flush_addr(vaddr: usize) {
        let cur_asid = register::asid::read().asid();
        core::arch::asm!(
            r"
            dbar 0
            invtlb 0x5, {asid}, {va}
            ",
            asid = in(reg) cur_asid,
            va = in(reg) vaddr,
            options(nostack)
        );
    }

    unsafe fn tlb_flush_asid(asid: usize) {
        core::arch::asm!(
            r"
            dbar 0
            invtlb 0x4, {asid}, $r0
            ",
            asid = in(reg) asid,
            options(nostack)
        );
    }

    unsafe fn tlb_flush_all() {
        core::arch::asm!(
            r"
            dbar 0
            invtlb 0x0, $r0, $r0
            ",
            options(nostack)
        );
    }

    #[inline]
    unsafe fn enable_interrupt() {
        core::arch::asm!("csrxchg {v}, {mask}, 0", v = inout(reg) 4usize => _,
            mask = in(reg) 4usize, options(nostack));
    }

    #[inline]
    unsafe fn disable_interrupt() {
        core::arch::asm!("csrxchg {v}, {mask}, 0", v = inout(reg) 0usize => _,
            mask = in(reg) 4usize, options(nostack));
    }

    unsafe fn enable_timer_interrupt() {
        let lie = register::ecfg::read().lie();
        register::ecfg::set_lie(lie | LineBasedInterrupt::TIMER);
    }
    
    #[inline]
    unsafe fn is_interrupt_enabled() -> bool {
        register::crmd::read().ie()
    }
    
    unsafe fn clear_sum() {
        // do nothing
    }
    
    unsafe fn set_sum() {
        // do nothing
    }
    
    unsafe fn shutdown(failure: bool) -> ! {
        Instruction::disable_interrupt();
        println!("[CINPHAL] system shutdown, failure: {}", failure);
        (POWEROFF_REG_MMIO as *mut u8).write_volatile(POWEROFF_VALUE);
        loop {}
    }
    
    fn hart_start(hartid: usize, _opaque: usize) {
        loongArch64::ipi::csr_mail_send((Constant::KERNEL_ENTRY_PA | Constant::KERNEL_ADDR_SPACE.start) as u64, hartid, 0);
        loongArch64::ipi::send_ipi_single(hartid, 1);
    }
    
    fn set_tp(hartid: usize) {
        unsafe {
            core::arch::asm!(
                "move $tp, {}",
                in(reg) hartid,
            );
        }
    }
    
    fn get_tp() -> usize {
        let mut tp: usize;
        unsafe {
            core::arch::asm!(
                "move {}, $tp",
                out(reg) tp,
            );
        }
        tp
    }
    
    #[inline]
    fn set_float_status_clean() {
        #[cfg(not(feature = "smp"))]
        let cpuid = 0;
        #[cfg(feature = "smp")]
        let cpuid = register::cpuid::read().core_id();
        #[allow(static_mut_refs)]
        unsafe {
            // Keep this task's FP unit enabled across ordinary syscalls.
            // Scheduling and exec revoke ownership before another user runs.
            let desired = FP_ACTIVE[cpuid];
            if register::euen::read().fpe() != desired {
                register::euen::set_fpe(desired);
            }
        }
    }

    unsafe fn enable_external_interrupt() {
        let lie = register::ecfg::read().lie();
        register::ecfg::set_lie(
            lie | LineBasedInterrupt::HWI0 | LineBasedInterrupt::HWI1 | LineBasedInterrupt::HWI2 | LineBasedInterrupt::HWI3
            | LineBasedInterrupt::HWI4 | LineBasedInterrupt::HWI5 | LineBasedInterrupt::HWI6 | LineBasedInterrupt::HWI7
        );
    }
}