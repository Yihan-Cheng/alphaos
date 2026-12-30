// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! useful utils for kernel
//! 

pub mod async_utils;
pub mod path;
pub mod string;
pub mod ring_buffer;
pub(crate) mod page_stream;
pub mod macro_utils;
pub mod round;
pub mod timer;
#[cfg(all(target_arch = "riscv64", not(feature = "smp")))]
pub(crate) mod zero_rv64;

pub use async_utils::*;
pub use path::*;
pub use string::*;
pub use ring_buffer::*;
pub use macro_utils::*;
pub use round::*;

#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(include_str!("bulk_rv64.S"));

#[cfg(target_arch = "loongarch64")]
core::arch::global_asm!(include_str!("bulk_la64.S"));

#[cfg(target_arch = "loongarch64")]
#[inline]
fn bulk_la64(dst: &mut [u8], src: Option<&[u8]>) -> usize {
    unsafe extern "C" {
        fn alpha_bulk_la64(dst: *mut u8, src: *const u8, len: usize);
    }
    let caps: usize;
    unsafe { core::arch::asm!("cpucfg {}, {}", out(reg) caps, in(reg) 2usize, options(nostack, nomem)); }
    if caps & 0xc0 != 0xc0 { return 0; }
    let len = dst.len() & !31;
    // Bound the time with interrupts masked. Caller has already validated
    // both ranges, including user pages, before providing the slices.
    for i in (0..len).step_by(4096) {
        let n = (len - i).min(4096);
        let input = src.map_or(core::ptr::null(), |s| s[i..i+n].as_ptr());
        unsafe { alpha_bulk_la64(dst[i..i+n].as_mut_ptr(), input, n); }
    }
    len
}

/// 16x-unrolled 128-byte word copy optimized for QEMU TCG (minimizes branch overhead).
#[inline]
pub fn fast_copy(dst: &mut [u8], src: &[u8]) {
    let mut len = dst.len();
    assert_eq!(len, src.len());
    match len {
        1 => { dst[0] = src[0]; return; }
        4 => { dst[..4].copy_from_slice(&src[..4]); return; }
        8 => { dst[..8].copy_from_slice(&src[..8]); return; }
        _ => {}
    }
    let mut d = dst.as_mut_ptr();
    let mut s = src.as_ptr();
    #[cfg(target_arch = "loongarch64")]
    if len >= 512 {
        let n = bulk_la64(dst, Some(src));
        if n != 0 {
            match len - n {
                0 => {}
                8 => dst[n..n+8].copy_from_slice(&src[n..n+8]),
                _ => dst[n..].copy_from_slice(&src[n..]),
            }
            return;
        }
    }
    // Do this before alignment peeling. The assembly only performs
    // scalar loads/stores and accesses exactly the specified byte range.
    #[cfg(target_arch = "riscv64")]
    if len >= 128 {
        let aligned = (d as usize | s as usize) & 7 == 0;
        #[cfg(not(feature = "smp"))]
        let aligned = aligned || zero_rv64::unaligned_ram();
        if aligned {
            unsafe extern "C" {
                fn alpha_copy_rv64(dst: *mut u8, src: *const u8, size: usize);
            }
            let bytes = len & !7;
            unsafe { alpha_copy_rv64(d, s, bytes); }
            if bytes != len { dst[bytes..].copy_from_slice(&src[bytes..]); }
            return;
        }
    }
    if len >= 72 && ((d as usize) & 7) == ((s as usize) & 7) {
        let prefix = (8 - ((d as usize) & 7)) & 7;
        if prefix != 0 {
            unsafe {
                core::ptr::copy_nonoverlapping(s, d, prefix);
                d = d.add(prefix);
                s = s.add(prefix);
            }
            len -= prefix;
        }
    }
    if len >= 64 && (((d as usize) | (s as usize)) & 7) == 0 {
        let mut rem = len;
        unsafe {
            while rem >= 128 {
                let d64 = d as *mut u64;
                let s64 = s as *const u64;
                let v0 = *s64;
                let v1 = *s64.add(1);
                let v2 = *s64.add(2);
                let v3 = *s64.add(3);
                let v4 = *s64.add(4);
                let v5 = *s64.add(5);
                let v6 = *s64.add(6);
                let v7 = *s64.add(7);
                *d64 = v0;
                *d64.add(1) = v1;
                *d64.add(2) = v2;
                *d64.add(3) = v3;
                *d64.add(4) = v4;
                *d64.add(5) = v5;
                *d64.add(6) = v6;
                *d64.add(7) = v7;
                let v8 = *s64.add(8);
                let v9 = *s64.add(9);
                let v10 = *s64.add(10);
                let v11 = *s64.add(11);
                let v12 = *s64.add(12);
                let v13 = *s64.add(13);
                let v14 = *s64.add(14);
                let v15 = *s64.add(15);
                *d64.add(8) = v8;
                *d64.add(9) = v9;
                *d64.add(10) = v10;
                *d64.add(11) = v11;
                *d64.add(12) = v12;
                *d64.add(13) = v13;
                *d64.add(14) = v14;
                *d64.add(15) = v15;
                d = d.add(128);
                s = s.add(128);
                rem -= 128;
            }
            while rem >= 64 {
                let d64 = d as *mut u64;
                let s64 = s as *const u64;
                let v0 = *s64;
                let v1 = *s64.add(1);
                let v2 = *s64.add(2);
                let v3 = *s64.add(3);
                let v4 = *s64.add(4);
                let v5 = *s64.add(5);
                let v6 = *s64.add(6);
                let v7 = *s64.add(7);
                *d64 = v0;
                *d64.add(1) = v1;
                *d64.add(2) = v2;
                *d64.add(3) = v3;
                *d64.add(4) = v4;
                *d64.add(5) = v5;
                *d64.add(6) = v6;
                *d64.add(7) = v7;
                d = d.add(64);
                s = s.add(64);
                rem -= 64;
            }
            while rem >= 8 {
                *(d as *mut u64) = *(s as *const u64);
                d = d.add(8);
                s = s.add(8);
                rem -= 8;
            }
            if rem > 0 {
                core::ptr::copy_nonoverlapping(s, d, rem);
            }
        }
    } else {
        // The ABI memcpy assembles differently aligned words from
        // two in-bounds loads, also for a partial vector tail.
        dst.copy_from_slice(src);
    }
}

/// 16x-unrolled 128-byte zeroing optimized for QEMU TCG.
#[inline]
pub fn fast_zero(dst: &mut [u8]) {
    let len = dst.len();
    if len == 1 { dst[0] = 0; return; }
    #[cfg(all(target_arch = "riscv64", not(feature = "smp")))]
    if len >= 256 && zero_rv64::clear(dst) { return; }
    let mut d = dst.as_mut_ptr();
    #[cfg(target_arch = "loongarch64")]
    if len >= 512 {
        let n = bulk_la64(dst, None);
        if n != 0 {
            dst[n..].fill(0);
            return;
        }
    }
    if len >= 64 && ((d as usize) & 7) == 0 {
        let mut rem = len;
        unsafe {
            while rem >= 128 {
                let d64 = d as *mut u64;
                *d64 = 0;
                *d64.add(1) = 0;
                *d64.add(2) = 0;
                *d64.add(3) = 0;
                *d64.add(4) = 0;
                *d64.add(5) = 0;
                *d64.add(6) = 0;
                *d64.add(7) = 0;
                *d64.add(8) = 0;
                *d64.add(9) = 0;
                *d64.add(10) = 0;
                *d64.add(11) = 0;
                *d64.add(12) = 0;
                *d64.add(13) = 0;
                *d64.add(14) = 0;
                *d64.add(15) = 0;
                d = d.add(128);
                rem -= 128;
            }
            while rem >= 64 {
                let d64 = d as *mut u64;
                *d64 = 0;
                *d64.add(1) = 0;
                *d64.add(2) = 0;
                *d64.add(3) = 0;
                *d64.add(4) = 0;
                *d64.add(5) = 0;
                *d64.add(6) = 0;
                *d64.add(7) = 0;
                d = d.add(64);
                rem -= 64;
            }
            while rem >= 8 {
                *(d as *mut u64) = 0;
                d = d.add(8);
                rem -= 8;
            }
            if rem > 0 {
                core::ptr::write_bytes(d, 0, rem);
            }
        }
    } else {
        dst.fill(0);
    }
}

// For one already verified page, there is no second page to split or
// remainder to handle on a complete word/vector transfer. Other lengths,
// alignments and CPU configurations retain the general copying routine.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn copy_resident(dst: &mut [u8], src: &[u8]) {
    let len = dst.len();
    assert_eq!(len, src.len());
    #[cfg(target_arch = "riscv64")]
    if len >= 128 && (len | dst.as_ptr() as usize | src.as_ptr() as usize) & 7 == 0 {
        unsafe extern "C" {
            fn alpha_copy_rv64(dst: *mut u8, src: *const u8, len: usize);
        }
        // SAFETY: positive whole words in disjoint aligned RAM ranges.
        unsafe { alpha_copy_rv64(dst.as_mut_ptr(), src.as_ptr(), len); }
        return;
    }
    #[cfg(target_arch = "loongarch64")]
    if len >= 512 && len <= crate::config::PAGE_SIZE {
        let caps: usize;
        unsafe {
            core::arch::asm!("cpucfg {}, {}", out(reg) caps, in(reg) 2usize, options(nostack, nomem));
        }
        if caps & 0xc0 == 0xc0 {
            unsafe extern "C" {
                fn alpha_bulk_la64(dst: *mut u8, src: *const u8, len: usize);
            }
            // SAFETY: positive whole vectors, at most one page. Use
            // the ordinary helper that saves and restores LASX state.
            let whole = len & !31;
            unsafe { alpha_bulk_la64(dst.as_mut_ptr(), src.as_ptr(), whole); }
            match len - whole {
                0 => {}
                8 => dst[whole..whole+8].copy_from_slice(&src[whole..whole+8]),
                _ => dst[whole..].copy_from_slice(&src[whole..]),
            }
            return;
        }
    }
    crate::utils::fast_copy(dst, src);
}
