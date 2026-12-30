// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use core::{fmt::Debug, marker::PhantomData, ops::{Add, Deref, DerefMut, Sub}, ptr::null_mut, slice, str};

use alloc::sync::Arc;
use hal::{addr::{VirtAddr, VirtAddrHal}, constant::{Constant, ConstantsHal}, pagetable::MapPerm, println};

use crate::{mm::vm::UserVmPagesLocker, processor::context::SumGuard, sync::mutex::{spin_mutex::MutexGuard, spin_rw_mutex::SpinRwMutex, MutexSupport, SpinNoIrq, SpinRwLock}, syscall::SysError};

use super::{vm::{PageFaultAccessType, UserVmSpaceHal}, UserVmSpace};

pub trait UserPtrPerm {}

pub trait UserPtrWrite: UserPtrPerm {}

pub trait UserPtrRead: UserPtrPerm {}

#[derive(Debug, Clone, Copy)]
pub struct ReadMark;

#[derive(Debug, Clone, Copy)]
pub struct WriteMark;

impl UserPtrPerm for ReadMark {}
impl UserPtrPerm for WriteMark{}

impl UserPtrRead for ReadMark {}
impl UserPtrRead for WriteMark {}
impl UserPtrWrite for WriteMark {}


#[repr(C)]
pub struct UserPtrRaw<T> {
    ptr: *mut T
}

impl<T> Debug for UserPtrRaw<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UserPtrRaw").field("ptr", &self.ptr).finish()
    }
}

impl<T> Clone for UserPtrRaw<T> {
    fn clone(&self) -> Self {
        Self { ptr: self.ptr }
    }
}

impl<T> Copy for UserPtrRaw<T> {}

impl<T> UserPtrRaw<T> {
    /// new user pointer
    pub fn new(ptr: *const T) -> Self {
        Self {
            ptr: ptr as *mut T
        }
    }

    pub fn cast<T2>(self) -> UserPtrRaw<T2> {
        UserPtrRaw {
            ptr: self.ptr as *mut T2
        }
    }

    pub fn ensure_read(self, vm: &mut UserVmSpace) -> Option<UserPtr<T, ReadMark>> {
        let va = VirtAddr(self.ptr as usize);
        vm.ensure_access(va, size_of::<T>(), PageFaultAccessType::READ).ok()?;
        Some(UserPtr { raw: self, _mark: PhantomData, _sum_guard: SumGuard::new(), locker: UserVmPagesLocker {  } })
    }

    pub fn ensure_read_with_lock(self, vm: &SpinRwMutex<UserVmSpace, impl MutexSupport>) -> Option<UserPtr<T, ReadMark>> {
        let va = VirtAddr(self.ptr as usize);
        UserVmSpace::ensure_access_in_lock(vm, va, size_of::<T>(), PageFaultAccessType::READ).ok()?;
        Some(UserPtr { raw: self, _mark: PhantomData, _sum_guard: SumGuard::new(), locker: UserVmPagesLocker {  } })
    }

    pub fn ensure_write(self, vm: &mut UserVmSpace) -> Option<UserPtr<T, WriteMark>> {
        let va = VirtAddr(self.ptr as usize);
        vm.ensure_access(va, size_of::<T>(), PageFaultAccessType::WRITE).ok()?;
        Some(UserPtr { raw: self, _mark: PhantomData, _sum_guard: SumGuard::new(), locker: UserVmPagesLocker {  }  })
    }

    pub fn ensure_write_with_lock(self, vm: &SpinRwMutex<UserVmSpace, impl MutexSupport>) -> Option<UserPtr<T, WriteMark>> {
        let va = VirtAddr(self.ptr as usize);
        UserVmSpace::ensure_access_in_lock(vm, va, size_of::<T>(), PageFaultAccessType::WRITE).ok()?;
        Some(UserPtr { raw: self, _mark: PhantomData, _sum_guard: SumGuard::new(), locker: UserVmPagesLocker {  } })
    }


    pub fn reset(&mut self, ptr: *mut T) {
        self.ptr = ptr;
    }

    /// get the raw pointer unchecked
    pub unsafe fn to_raw_ptr_unchecked(&self) -> *mut T {
        self.ptr
    }
    
    /// get reference unchecked
    pub unsafe fn to_ref_unchecked(&self) -> & T {
        &*self.ptr
    }

    /// get mutable reference unchecked
    pub unsafe fn to_mut_unchecked(&self) -> &mut T {
        &mut *self.ptr
    }

    pub fn is_null(&self) -> bool {
        self.ptr.is_null()
    }
}

// On baseline RV64GC, counting trailing zero bits can require a software
// sequence. Only the first marked byte matters. Its isolated bit, shifted
// to the byte's low bit, selects the corresponding digit from this word.
#[inline]
fn first_zero_byte(mask: u64) -> usize {
    debug_assert_ne!(mask, 0);
    #[cfg(all(target_arch = "riscv64", not(target_feature = "zbb")))]
    {
        let byte = (mask & mask.wrapping_neg()) >> 7;
        (byte.wrapping_mul(0x0001_0203_0405_0607) >> 56) as usize
    }
    #[cfg(any(not(target_arch = "riscv64"), target_feature = "zbb"))]
    { mask.trailing_zeros() as usize / 8 }
}

impl UserPtrRaw<u8> {
    /// Snapshot short strings from one readable page in a single scan.
    /// On a page boundary or a long string, use the normal faulting walk.
    #[inline(always)]
    pub(crate) fn short_cstr(&self, vm: &mut UserVmSpace, buf: &mut crate::utils::path::PathBuffer)
        -> Result<Option<(usize, bool)>, SysError>
    {
        let addr = self.ptr as usize;
        if addr & (Constant::PAGE_SIZE - 1) > Constant::PAGE_SIZE - 64 {
            return Ok(None);
        }
        vm.ensure_read_page(addr).map_err(|_| SysError::EFAULT)?;
        let _guard = SumGuard::new();
        let mut high = 0u64;
        for (i, out) in buf.0.chunks_exact_mut(8).enumerate() {
            let ptr = unsafe { self.ptr.add(i * 8).cast::<u64>() };
            // The page was checked above. Keep aligned loads distinct from
            // unaligned ones. A volatile word read also prevents LLVM from
            // coalescing both into eight byte reads on strict-alignment CPUs.
            let w = unsafe {
                if addr & 7 == 0 { ptr.read_volatile() } else { ptr.read_unaligned() }
            };
            // Bytes after NUL can only force an extra UTF-8 check.
            high |= w;
            #[cfg(all(target_arch = "riscv64", target_feature = "zbb"))]
            let zeros = {
                let nonzero: u64;
                unsafe {
                    core::arch::asm!("orc.b {nz}, {word}", nz = out(reg) nonzero,
                        word = in(reg) w, options(nomem, nostack, pure));
                }
                !nonzero
            };
            #[cfg(not(all(target_arch = "riscv64", target_feature = "zbb")))]
            let zeros = w.wrapping_sub(0x0101_0101_0101_0101) & !w & 0x8080_8080_8080_8080;
            // PathBuffer is 8-byte aligned and each chunk is exactly one word.
            unsafe { out.as_mut_ptr().cast::<u64>().write(w); }
            if zeros != 0 {
                return Ok(Some((i * 8 + first_zero_byte(zeros), high & 0x8080_8080_8080_8080 == 0)));
            }
        }
        Ok(None)
    }

    pub fn cstr_slice(self, vm: &mut UserVmSpace) -> Result<UserSlice<u8, ReadMark>, SysError> {
        self.cstr_slice_with_limit(vm, 4096)
    }

    pub fn cstr_slice_with_limit(self, vm: &mut UserVmSpace, max_len: usize) -> Result<UserSlice<u8, ReadMark>, SysError> {
        let sum_guard = SumGuard::new();
        let mut cur = self.ptr;
        let mut len = 0;
        loop {
            vm.ensure_read_page(cur as usize).map_err(|_| SysError::EFAULT)?;
            let pg_end = ((cur as usize + Constant::PAGE_SIZE) & !(Constant::PAGE_SIZE - 1)) as *mut u8;
            while cur != pg_end {
                // Aligned words stay inside this already faulted-in page.
                if (cur as usize) & 7 == 0 && max_len - len >= 8 {
                    let word = unsafe { cur.cast::<u64>().read() };
                    let zeros = word.wrapping_sub(0x0101_0101_0101_0101)
                        & !word & 0x8080_8080_8080_8080;
                    if zeros != 0 {
                        return Ok(UserSlice {
                            raw: UserSliceRaw { len: len + first_zero_byte(zeros), ptr: self.ptr },
                            _mark: PhantomData,
                            _sum_guard: sum_guard,
                            locker: UserVmPagesLocker {},
                        });
                    }
                    len += 8;
                    cur = unsafe { cur.add(8) };
                    continue;
                }
                if unsafe { *cur != 0u8 } {
                    len += 1;
                } else {
                    return Ok(UserSlice {
                        raw: UserSliceRaw { len, ptr: self.ptr },
                        _mark: PhantomData,
                        _sum_guard: sum_guard,
                        locker: UserVmPagesLocker { },
                    });
                }
                if len > max_len {
                    return Err(SysError::ENAMETOOLONG)
                }
                cur = unsafe { cur.add(1) };
            }
            cur = pg_end;
        }
    }
}

impl<T> From<*mut T> for UserPtrRaw<T> {
    fn from(value: *mut T) -> Self {
        Self { ptr: value } 
    }
}

impl<T> From<*const T> for UserPtrRaw<T> {
    fn from(value: *const T) -> Self {
        Self { ptr: value as *mut T } 
    }
}

impl<T> PartialEq<*mut T> for UserPtrRaw<T> {
    fn eq(&self, other: &*mut T) -> bool {
        self.ptr == *other
    }
}

impl<T> PartialEq<*const T> for UserPtrRaw<T> {
    fn eq(&self, other: &*const T) -> bool {
        self.ptr as *const T == *other
    }
}

impl<T> PartialEq<&mut T> for UserPtrRaw<T> {
    fn eq(&self, other: &&mut T) -> bool {
        self.ptr as *const _ == (*other) as *const _
    }
}

impl<T> PartialEq<&T> for UserPtrRaw<T> {
    fn eq(&self, other: &&T) -> bool {
        self.ptr as *const _ == (*other) as *const _
    }
}

impl<T> PartialEq for UserPtrRaw<T> {
    fn eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}

impl<T> Add<usize> for UserPtrRaw<T> {
    type Output = Self;

    fn add(self, rhs: usize) -> Self::Output {
        Self {
            ptr: unsafe { self.ptr.add(rhs) },
        }
    }
}

impl<T> Sub<usize> for UserPtrRaw<T> {
    type Output = Self;

    fn sub(self, rhs: usize) -> Self::Output {
        Self {
            ptr: unsafe { self.ptr.sub(rhs) },
        }
    }
}

unsafe impl<T> Send for UserPtrRaw<T> {}

#[derive(Clone)]
pub struct UserPtr<T, P: UserPtrPerm> {
    pub raw: UserPtrRaw<T>,
    _mark: PhantomData<P>,
    _sum_guard: SumGuard,
    locker: UserVmPagesLocker
}

impl<T, P: UserPtrPerm> Deref for UserPtr<T, P>  {
    type Target = UserPtrRaw<T>;

    fn deref(&self) -> &Self::Target {
        &self.raw
    }
}

impl<'a, T, P: UserPtrPerm> DerefMut for UserPtr<T, P>  {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.raw
    }
}

impl<T, P: UserPtrPerm> UserPtr<T, P> {
    pub fn cast<T2>(self) -> UserPtr<T2, P> {
        UserPtr { raw: self.raw.cast(), _mark: PhantomData, _sum_guard: self._sum_guard, locker: self.locker }
    }

    pub unsafe fn cast_perm<P2: UserPtrPerm>(self) -> UserPtr<T, P2> {
        UserPtr { raw: self.raw, _mark: PhantomData, _sum_guard: self._sum_guard, locker: self.locker }
    }
}


impl<T, P: UserPtrPerm> Debug for UserPtr<T, P> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UserPtr").field("raw", &self.raw).finish()
    }
}

impl<T, P: UserPtrRead> UserPtr<T, P> {
    pub fn to_ref(&self) -> &T {
        unsafe { &*self.raw.ptr }
    }
}

impl<T, P: UserPtrWrite> UserPtr<T, P> {
    pub fn to_read(self) -> Option<UserPtr<T, ReadMark>> {
        Some(UserPtr { raw: self.raw, _mark: PhantomData, _sum_guard: self._sum_guard, locker: self.locker })
    }

    pub fn to_mut(&self) -> &mut T {
        unsafe { &mut *self.raw.ptr }
    }

    pub fn write(&self, val: T) {
        unsafe {
            self.raw.ptr.write(val);
        }
    }
}

unsafe impl<T, P: UserPtrPerm> Send for UserPtr<T, P> {}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UserSliceRaw<T> {
    len: usize,
    ptr: *mut T,
}

impl<T> Debug for UserSliceRaw<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UserSliceRaw").field("len", &self.len).field("ptr", &self.ptr).finish()
    }
}

#[cfg(not(feature = "smp"))]
impl UserSliceRaw<u8> {
    /// Recheck a byte buffer after a blocking short read. A single-page
    /// destination can use the same permission cache as a scalar store.
    #[inline(always)]
    pub(crate) fn recheck_write(self, vm: &mut UserVmSpace) -> Option<UserSlice<u8, WriteMark>> {
        let addr = self.ptr as usize;
        let left = crate::config::PAGE_SIZE - addr % crate::config::PAGE_SIZE;
        if self.len == 0 || self.len > left {
            return self.ensure_write(vm);
        }
        vm.ensure_write_page(addr).ok()?;
        Some(UserSlice {
            raw: self, _mark: PhantomData, _sum_guard: SumGuard::new(),
            locker: UserVmPagesLocker {},
        })
    }
}

impl<T> UserSliceRaw<T> {
    /// new user pointer
    pub fn new(ptr: *const T, len: usize) -> Self {
        Self {
            len,
            ptr: ptr as *mut T,
        }
    }

    // The transport must not materialize a slice while changing a PTE.
    #[inline]
    pub(crate) fn range(&self) -> (usize, usize) { (self.ptr as usize, self.len) }

    /// get the raw pointer unchecked
    pub unsafe fn to_raw_ptr_unchecked(&self) -> *mut [T] {
        core::slice::from_raw_parts_mut(self.ptr, self.len)
    }
    
    /// get reference unchecked
    pub unsafe fn to_ref_unchecked(&self) -> & [T] {
        &*core::slice::from_raw_parts(self.ptr, self.len)
    }

    /// get mutable reference unchecked
    pub unsafe fn to_mut_unchecked(&self) -> &mut [T] {
        &mut *core::slice::from_raw_parts_mut(self.ptr, self.len)
    }

    pub fn ensure_read(self, vm: &mut UserVmSpace) -> Option<UserSlice<T, ReadMark>> {
        let va = VirtAddr(self.ptr as usize);
        vm.ensure_access(va, size_of::<T>().checked_mul(self.len)?, PageFaultAccessType::READ).ok()?;
        Some(UserSlice { raw: self, _mark: PhantomData, _sum_guard: SumGuard::new(), locker: UserVmPagesLocker {  } })
    }

    pub fn ensure_read_with_lock(self, vm: &SpinRwMutex<UserVmSpace, impl MutexSupport>) -> Option<UserSlice<T, ReadMark>> {
        let va = VirtAddr(self.ptr as usize);
        UserVmSpace::ensure_access_in_lock(vm, va, size_of::<T>().checked_mul(self.len)?, PageFaultAccessType::READ).ok()?;
        Some(UserSlice { raw: self, _mark: PhantomData, _sum_guard: SumGuard::new(), locker: UserVmPagesLocker {  } })
    }

    pub fn ensure_write(self, vm: &mut UserVmSpace) -> Option<UserSlice<T, WriteMark>> {
        let va = VirtAddr(self.ptr as usize);
        vm.ensure_access(va, size_of::<T>().checked_mul(self.len)?, PageFaultAccessType::WRITE).ok()?;
        Some(UserSlice { raw: self, _mark: PhantomData, _sum_guard: SumGuard::new(), locker: UserVmPagesLocker {  }  })
    }

    pub fn ensure_write_with_lock(self, vm: &SpinRwMutex<UserVmSpace, impl MutexSupport>) -> Option<UserSlice<T, WriteMark>> {
        let va = VirtAddr(self.ptr as usize);
        UserVmSpace::ensure_access_in_lock(vm, va, size_of::<T>().checked_mul(self.len)?, PageFaultAccessType::WRITE).ok()?;
        Some(UserSlice { raw: self, _mark: PhantomData, _sum_guard: SumGuard::new(), locker: UserVmPagesLocker {  } })
    }
}

impl<T, P: UserPtrPerm> Deref for UserSlice<T, P>  {
    type Target = UserSliceRaw<T>;

    fn deref(&self) -> &Self::Target {
        &self.raw
    }
}

impl<'a, T, P: UserPtrPerm> DerefMut for UserSlice<T, P>  {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.raw
    }
}

unsafe impl<T> Send for UserSliceRaw<T> {}

#[derive(Clone)]
pub struct UserSlice<T, P: UserPtrPerm> {
    pub raw: UserSliceRaw<T>,
    _mark: PhantomData<P>,
    _sum_guard: SumGuard,
    locker: UserVmPagesLocker
}

impl<T, P: UserPtrPerm> Debug for UserSlice<T, P> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UserSlice").field("raw", &self.raw).finish()
    }
}

impl<T, P: UserPtrPerm> UserSlice<T, P> {
    pub unsafe fn cast_perm<P2: UserPtrPerm>(self) -> UserSlice<T, P2> {
        UserSlice {
            raw: self.raw,
            _mark: PhantomData,
            _sum_guard: self._sum_guard,
            locker: self.locker
        }
    }
}

impl<T, P: UserPtrRead> UserSlice<T, P> {
    pub fn to_ref<'a>(&'a self) -> &'a [T] {
        unsafe { self.raw.to_ref_unchecked() }
    }
}

impl<P: UserPtrRead> UserSlice<u8, P> {
    pub fn to_str<'a>(&'a self) -> Result<&'a str, str::Utf8Error> {
        unsafe {
            str::from_utf8(self.raw.to_ref_unchecked())
        }
    }
}


impl<T, P: UserPtrWrite> UserSlice<T, P> {
    pub fn to_mut<'a>(&'a self) -> &'a mut [T] {
        unsafe { self.raw.to_mut_unchecked() }
    }
}

unsafe impl<T, P: UserPtrPerm> Send for UserSlice<T, P> {}
