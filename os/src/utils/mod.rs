//! useful utils for kernel
//! 

pub mod async_utils;
pub mod path;
pub mod string;
pub mod ring_buffer;
pub mod macro_utils;
pub mod round;
pub mod timer;

pub use async_utils::*;
pub use path::*;
pub use string::*;
pub use ring_buffer::*;
pub use macro_utils::*;
pub use round::*;

// One aligned cache line. Callers establish 8-byte alignment, bounds and
// non-overlap. Keep only one line's worth of loads live at once.
#[inline(always)]
unsafe fn copy_line(dst: *mut u8, src: *const u8) {
    let d = dst.cast::<u64>();
    let s = src.cast::<u64>();
    let words = [*s, *s.add(1), *s.add(2), *s.add(3), *s.add(4), *s.add(5), *s.add(6), *s.add(7)];
    d.cast::<[u64; 8]>().write(words);
}

#[inline(always)]
unsafe fn zero_line(dst: *mut u8) {
    dst.cast::<[u64; 8]>().write([0; 8]);
}

/// Bulk word copy with a byte fallback for mismatched alignments.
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
            while rem >= 512 {
                copy_line(d, s);
                copy_line(d.add(64), s.add(64));
                copy_line(d.add(128), s.add(128));
                copy_line(d.add(192), s.add(192));
                copy_line(d.add(256), s.add(256));
                copy_line(d.add(320), s.add(320));
                copy_line(d.add(384), s.add(384));
                copy_line(d.add(448), s.add(448));
                d = d.add(512);
                s = s.add(512);
                rem -= 512;
            }
            while rem >= 64 {
                copy_line(d, s);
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
        dst.copy_from_slice(src);
    }
}

/// Zero whole aligned lines before clearing the tail.
#[inline]
pub fn fast_zero(dst: &mut [u8]) {
    let len = dst.len();
    let mut d = dst.as_mut_ptr();
    if len >= 64 && ((d as usize) & 7) == 0 {
        let mut rem = len;
        unsafe {
            while rem >= 512 {
                zero_line(d);
                zero_line(d.add(64));
                zero_line(d.add(128));
                zero_line(d.add(192));
                zero_line(d.add(256));
                zero_line(d.add(320));
                zero_line(d.add(384));
                zero_line(d.add(448));
                d = d.add(512);
                rem -= 512;
            }
            while rem >= 64 {
                zero_line(d);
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