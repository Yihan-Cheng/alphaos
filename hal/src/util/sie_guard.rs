// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.

use crate::component::instruction::{Instruction, InstructionHal};
/// Sie Guard
pub struct SieGuard(bool);

impl SieGuard {
    /// Construct a SieGuard
    #[inline(always)]
    pub fn new() -> Self {
        // Read and clear only the interrupt-enable bit as one operation.
        // Nested guards remember that interrupts were already disabled.
        let previous: usize;
        unsafe {
            #[cfg(target_arch = "riscv64")]
            core::arch::asm!("csrrci {}, sstatus, 2", out(reg) previous, options(nostack));
            #[cfg(target_arch = "loongarch64")]
            core::arch::asm!("csrxchg {v}, {mask}, 0", v = inout(reg) 0usize => previous,
                mask = in(reg) 4usize, options(nostack));
        }
        #[cfg(target_arch = "riscv64")]
        return Self(previous & 2 != 0);
        #[cfg(target_arch = "loongarch64")]
        return Self(previous & 4 != 0);
    }
}
impl Drop for SieGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                Instruction::enable_interrupt();
            }
        }
    }
}