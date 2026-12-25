//! Use Zicboz only when both the device tree and firmware permit it.
use core::sync::atomic::{AtomicBool, Ordering};

// The C ABI memcpy and memmove paths read the same byte. Leave it
// cleared until the RAM capability has been identified on the boot CPU.
unsafe extern "C" { static alpha_ram_ual: AtomicBool; }
static ZERO64: AtomicBool = AtomicBool::new(false);

#[repr(align(64))]
struct Block([u8; 64]);

pub(crate) fn init(tree: &fdt::Fdt) {
    let Some(cpu) = tree.cpus().next() else { return; };
    // Zicclsm covers ordinary loads and stores on coherent, cacheable
    // memory. The copy helper is for RAM only, never MMIO. A different
    // CPU or an older DTB falls back to aligned loads and shift/merge.
    if cpu.property("riscv,isa").and_then(|p| p.as_str())
        .is_some_and(|isa| isa.split('_').any(|ext| ext == "zicclsm"))
    {
        unsafe { alpha_ram_ual.store(true, Ordering::Relaxed); }
    }
    if cpu.property("riscv,cboz-block-size").and_then(|p| p.as_usize()) != Some(64)
        || !cpu.property("riscv,isa").and_then(|p| p.as_str())
            .is_some_and(|isa| isa.split('_').any(|ext| ext == "zicboz")) {
        return;
    }
    // M-mode can forbid cbo.zero even when the ISA advertises it. Probe
    // one aligned stack block under the existing fault-return vector.
    let mut block = Block([1; 64]);
    let mut addr = block.0.as_mut_ptr() as usize;
    unsafe {
        unsafe extern "C" { fn __user_rw_trap_vector(); }
        core::arch::asm!(
            "csrrci {status}, sstatus, 2",
            "csrrw {vector}, stvec, {entry}",
            ".word 0x0045200f", // cbo.zero 0(a0)
            "csrw stvec, {vector}",
            "csrw sstatus, {status}",
            entry = in(reg) __user_rw_trap_vector as *const () as usize,
            status = out(reg) _, vector = out(reg) _,
            inout("a0") addr, out("a1") _,
            options(nostack)
        );
    }
    if addr != 0 && block.0 == [0; 64] {
        ZERO64.store(true, Ordering::Relaxed);
        log::info!("Zicboz enabled for aligned blocks");
    }
}

#[inline(always)]
pub(super) fn unaligned_ram() -> bool {
    unsafe { alpha_ram_ual.load(Ordering::Relaxed) }
}

/// A whole, aligned page can use a single unrolled sequence. The
/// device-tree check and the per-boot firmware probe are shared with
/// clear(). An unsupported CPU always falls back to ordinary stores.
#[inline(never)]
pub(crate) fn clear_page(page: &mut [u8; 4096]) {
    if ZERO64.load(Ordering::Relaxed) && page.as_ptr() as usize & 63 == 0 {
        // SAFETY: 64 * 64-byte blocks, starting at the verified aligned
        // address. This asm has memory effects and does not touch the stack.
        unsafe {
            core::arch::asm!(
                ".rept 64",
                ".word 0x0045200f",
                "addi a0, a0, 64",
                ".endr",
                inout("a0") page.as_mut_ptr() => _,
                options(nostack)
            );
        }
    } else {
        super::fast_zero(page);
    }
}

#[inline]
pub(super) fn clear(dst: &mut [u8]) -> bool {
    if !ZERO64.load(Ordering::Relaxed) || dst.as_ptr() as usize & 63 != 0 {
        return false;
    }
    // Each instruction writes exactly one cache block. Never round up.
    let mut runs = dst.chunks_exact_mut(512);
    for run in &mut runs {
        unsafe {
            core::arch::asm!(
                ".rept 8",
                ".word 0x0045200f",
                "addi a0, a0, 64",
                ".endr",
                inout("a0") run.as_mut_ptr() => _,
                options(nostack)
            );
        }
    }
    let mut blocks = runs.into_remainder().chunks_exact_mut(64);
    for block in &mut blocks {
        unsafe {
            core::arch::asm!(".word 0x0045200f", in("a0") block.as_mut_ptr(), options(nostack));
        }
    }
    blocks.into_remainder().fill(0);
    true
}
