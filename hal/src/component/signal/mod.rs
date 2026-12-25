//! Hardware abstract layer for signal context switching

use super::trap::TrapContext;

// Signal frames always contain 32 aligned, native-width register words.
// Use explicit word accesses so the compiler never emits a generic memcpy
// or touches adjacent extension/padding bytes. Works for either ABI and
// does not use the FP or vector registers that belong to the user.
#[inline(always)]
fn copy_registers(dst: &mut [usize; 32], src: &[usize; 32]) {
    macro_rules! copy {
        ($($i:literal),*) => {$(
            // Both arguments are complete, disjoint 32-word arrays.
            dst[$i] = unsafe { core::ptr::read_volatile(&src[$i]) };
        )*};
    }
    copy!(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
          16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31);
}

pub trait UContextHal {
    /// save current signal context
    /// include: blocked signals, current user_x
    fn save_current_context(&mut self, old_blocked_sigs: usize, cx: &TrapContext);
    /// restore to old trap context using the ucontext
    fn restore_old_context(&self, cx: &mut TrapContext);
}

#[cfg(target_arch = "riscv64")]
mod riscv64;

#[cfg(target_arch = "riscv64")]
#[allow(unused)]
pub use riscv64::*;

#[cfg(target_arch = "loongarch64")]
mod loongarch64;

#[cfg(target_arch = "loongarch64")]
#[allow(unused)]
pub use loongarch64::*;