// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
pub const MMIO: &[(usize, usize)] = &[
    (0x0010_0000, 0x00_2000), // VIRT_TEST/RTC  in virt machine
    (0x1000_1000, 0x00_1000), // Virtio Block in virt machine
    // (0x1fe0_01e0, 0x00_0100), // UART in virt machine
];

pub const MAX_PROCESSORS: usize = 8;

core::arch::global_asm!{
    "
    .section .rodata
    .global _dtb_start
    .global _dtb_end
    _dtb_start:
        .incbin \"hal/src/board/dtbs/loongarch64-qemu.dtb\"
    _end_end:
    "
}

// QEMU virt fw_cfg is accessed by the boot CPU before secondary CPUs run.
fn fw_cfg<const N: usize>(selector: u16) -> [u8; N] {
    let data = 0x8000_0000_1e02_0000usize as *mut u8;
    unsafe {
        core::ptr::write_volatile(data.add(8).cast::<u16>(), selector.to_be());
        core::array::from_fn(|_| core::ptr::read_volatile(data))
    }
}

pub fn boot_cpu_count() -> usize {
    usize::from(u16::from_le_bytes(fw_cfg(5))).clamp(1, MAX_PROCESSORS)
}

pub fn ram_end() -> usize {
    // QEMU virt places 256 MiB at zero and the rest at 0x80000000.
    let bytes = u64::from_le_bytes(fw_cfg(3)) as usize;
    0x8000_0000 + bytes.saturating_sub(0x1000_0000)
}
