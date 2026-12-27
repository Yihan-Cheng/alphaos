// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! The panic handler

use hal::instruction::{Instruction, InstructionHal};
use core::panic::PanicInfo;
use hal::println;

#[panic_handler]
/// panic handler
fn panic(info: &PanicInfo) -> ! {
    // Release builds compile out log macros. Keep the failure site visible
    // even if frame pointers are omitted or unwinding itself fails.
    if let Some(location) = info.location() {
        println!(
            "[kernel] Panicked at {}:{} {}",
            location.file(),
            location.line(),
            info.message()
        );
    } else {
        println!("[kernel] Panicked: {}", info.message());
    }
    hal::util::backtrace();
    unsafe { Instruction::shutdown(true) }
}
