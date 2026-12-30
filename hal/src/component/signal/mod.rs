// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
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

// All frame padding has a fixed length. Issue native stores instead
// of entering a variable length memset twice on every delivery.
#[inline(always)]
fn clear_words<const N: usize>(words: &mut [usize; N]) {
    const { assert!(N <= 66) };
    macro_rules! clear {
        ($($i:literal),*) => {$(
            if $i < N {
                unsafe { words.as_mut_ptr().add($i).write_volatile(0) }
            }
        )*};
    }
    clear!(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
           16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
           32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
           48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63,
           64, 65);
}

impl UContext {
    #[inline(always)]
    pub fn init_header(&mut self, link: usize, stack: SigStack) {
        self.uc_flags = 0;
        self.uc_link = link;
        self.uc_stack.ss_sp = stack.ss_sp;
        // Write flags plus their four ABI padding bytes. Don't copy
        // uninitialized padding from the kernel's alternate stack.
        const FLAGS: usize = core::mem::offset_of!(SigStack, ss_flags);
        const { assert!(FLAGS == 8 && core::mem::offset_of!(SigStack, ss_size) == 16) };
        unsafe {
            core::ptr::from_mut(&mut self.uc_stack).cast::<usize>().add(1)
                .write(stack.ss_flags as u32 as usize);
        }
        self.uc_stack.ss_size = stack.ss_size;
        clear_words(&mut self.uc_sig);
        self.__uc_pad = 0;
    }
}

pub trait UContextHal {
    /// # Safety
    /// cx must belong to the running thread, without a possible task
    /// switch while accessing the pinned, aligned user frame.
    unsafe fn save_current_context(&mut self, old_blocked_sigs: usize, cx: &TrapContext);
    /// # Safety
    /// Same as save_current_context. May update live user FP registers.
    unsafe fn restore_old_context(&self, cx: &mut TrapContext);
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