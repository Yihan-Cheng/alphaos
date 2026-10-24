use core::arch::asm;
core::arch::global_asm!(include_str!("entry.S"));

pub fn console_byte(byte: u8) {
    // Legacy SBI console putchar, supported by the QEMU OpenSBI firmware.
    unsafe {
        asm!("ecall", inlateout("a0") byte as usize => _,
             in("a7") 1usize, lateout("a1") _, options(nostack));
    }
}
pub fn shutdown(failed: bool) -> ! {
    // SBI System Reset: shutdown; reason 0 = normal, 1 = failure.
    unsafe {
        asm!("ecall", inlateout("a0") 0usize => _,
             inlateout("a1") usize::from(failed) => _,
             in("a6") 0usize, in("a7") 0x53525354usize, options(nostack));
        // QEMU virt finisher fallback.
        core::ptr::write_volatile(0x100000 as *mut u32,
                                 if failed { 0x13333 } else { 0x5555 });
    }
    loop { unsafe { asm!("wfi"); } }
}
