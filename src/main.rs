#![no_std]
#![no_main]
mod arch;
use core::panic::PanicInfo;

fn print(text: &str) {
    for byte in text.bytes() { arch::riscv64::console_byte(byte); }
}

#[no_mangle]
pub extern "C" fn kernel_main() -> ! {
    print("AlphaOS\n");
    print("KERNEL_BOOT_OK\n");
    assert_eq!(alphaos::mm::align_up(4097, 4096), Some(8192));
    print("KERNEL_SELFTEST_OK\n");
    print("KERNEL_SHUTDOWN_OK\n");
    arch::riscv64::shutdown(false)
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    print("KERNEL_PANIC\n");
    arch::riscv64::shutdown(true)
}
