//! The panic handler

use hal::instruction::{Instruction, InstructionHal};
use core::{arch::asm, panic::PanicInfo};
use hal::{addr::VirtAddrHal, constant::{Constant, ConstantsHal}, println};
use log::*;
use hal::addr::VirtAddr;

#[panic_handler]
/// panic handler
fn panic(info: &PanicInfo) -> ! {
    hal::util::backtrace();
    if let Some(location) = info.location() {
        error!(
            "[kernel] Panicked at {}:{} {}",
            location.file(),
            location.line(),
            info.message()
        );
    } else {
        error!("[kernel] Panicked: {}", info.message());
    }
    unsafe { Instruction::shutdown(true) }
}

// Use integer registers only. The tail call for irregular copies goes to
// the original implementation selected by the kernel linker.
#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(include_str!("copy-riscv64.S"));
#[cfg(target_arch = "loongarch64")]
core::arch::global_asm!(include_str!("copy-loongarch64.S"));
