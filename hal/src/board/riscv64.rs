// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
pub const MMIO: &[(usize, usize)] = &[
    (0x0010_0000, 0x00_2000), // VIRT_TEST/RTC  in virt machine
    (0x1000_0000, 0x00_0100), // UART in virt machine
    //(0x1000_1000, 0x00_1000), // Virtio Block in virt machine
    (0x1000_2000, 0x00_0200), // Virtio Net in virt machine
];

pub const MAX_PROCESSORS: usize = 8;

#[cfg(not(feature = "vf2"))]
core::arch::global_asm!{
    "
    .section .rodata
    .global _dtb_start
    .global _dtb_end
    _dtb_start:
        .incbin \"hal/src/board/dtbs/riscv64-qemu.dtb\"
    _end_end:
    "
}

#[cfg(feature = "vf2")]
core::arch::global_asm!{
    "
    .section .rodata
    .global _dtb_start
    .global _dtb_end
    _dtb_start:
        .incbin \"hal/src/board/dtbs/jh7110.dtb\"
    _end_end:
    "
}

// #[cfg(feature = "vf2")]
// core::arch::global_asm!{
//     "
//     .section .rodata
//     .global _dtb_start
//     .global _dtb_end
//     _dtb_start:
//         .incbin \"hal/src/board/dtbs/jh7110-starfive-visionfive-2-v1.3b.dtb\"
//     _end_end:
//     "
// }

// The early Sv39 mapping spans the largest contiguous virt RAM supported here.
pub const BOOT_RAM_LIMIT: usize = 0x2_8000_0000;
static RAM_END: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0xc000_0000);

pub(crate) fn discover_ram(dtb: usize) {
    if !(0x8000_0000..BOOT_RAM_LIMIT).contains(&dtb) { return; }
    if let Ok(tree) = unsafe { fdt::Fdt::from_ptr(dtb as *const u8) } {
        if let Some(region) = tree.memory().regions().find(|r| r.starting_address as usize == 0x8000_0000) {
            if let Some(size) = region.size {
                let end = 0x8000_0000usize.saturating_add(size).min(dtb);
                RAM_END.store(end, core::sync::atomic::Ordering::Release);
            }
        }
    }
}

pub fn ram_end() -> usize { RAM_END.load(core::sync::atomic::Ordering::Acquire) }
pub fn boot_cpu_count() -> usize { MAX_PROCESSORS }
