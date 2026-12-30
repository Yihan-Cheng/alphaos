// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use core::{alloc::Layout, ops::{Deref, DerefMut}, ptr::{self, NonNull}, sync::atomic::{AtomicUsize, Ordering}};

use alloc::alloc::{handle_alloc_error, Allocator, Global};

struct StrongArcPayload<T> {
    data: T,
    rc: AtomicUsize,
}

impl<T> StrongArcPayload<T> {
    fn get_rc(&self) -> usize {
        self.rc.load(Ordering::Acquire)
    }
}

/// Empty allocation left by the last strong reference. Holds neither
/// a value nor a live reference count. Only for Global allocations.
pub struct VacantStrong<T>(NonNull<StrongArcPayload<T>>);

// No T is present. Ownership of the allocation moves with the slot.
unsafe impl<T: Send> Send for VacantStrong<T> {}

impl<T> Drop for VacantStrong<T> {
    fn drop(&mut self) {
        // SAFETY: the final owner moved out T before creating this slot.
        unsafe { Global.deallocate(self.0.cast(), Layout::new::<StrongArcPayload<T>>()); }
    }
}

impl<T> VacantStrong<T> {
    /// Reserve only the allocation, without constructing a payload.
    /// VacantStrong::drop can free it even if it never receives a value.
    #[inline]
    pub fn try_reserve() -> Option<Self> {
        let block = Global.allocate(Layout::new::<StrongArcPayload<T>>()).ok()?;
        Some(Self(block.cast()))
    }

    /// Start an independent lifetime. No weak references exist.
    #[inline(always)]
    pub fn initialize(self, data: T) -> StrongArc<T> {
        let payload = core::mem::ManuallyDrop::new(self).0;
        // SAFETY: the slot exclusively owns correctly aligned storage.
        unsafe { payload.as_ptr().write(StrongArcPayload { data, rc: AtomicUsize::new(1) }); }
        StrongArc { payload, alloc: Global }
    }
}

/// 只有强引用计数的Arc
#[derive(Debug)]
pub struct StrongArc<
    T, 
    A: Allocator + Clone = Global,
> {
    payload: NonNull<StrongArcPayload<T>>,
    alloc: A,
}

unsafe impl<T: Send + Sync, A: Allocator + Clone + Send + Sync> Send for StrongArc<T, A> {}
unsafe impl<T: Send + Sync, A: Allocator + Clone + Send + Sync> Sync for StrongArc<T, A> {}

impl<T, A: Allocator + Clone> Clone for StrongArc<T, A> {
    fn clone(&self) -> Self {
        unsafe {
            self.payload.as_ref().rc.fetch_add(1, Ordering::Release);
        }
        Self { payload: self.payload.clone(), alloc: self.alloc.clone() }
    }
}

#[allow(unused, missing_docs)]
impl<T> StrongArc<T, Global> {
    pub fn new(data: T) -> Self {
        Self::new_in(data, Global)
    }

    /// Consume one strong reference. Only the last owner receives the
    /// payload, with the same release/acquire ordering as normal Drop.
    /// Global has no destructor and this type holds no weak references.
    #[inline]
    pub fn into_inner(self) -> Option<T> {
        self.into_vacant().map(|(value, _)| value)
    }

    /// Consume exactly one reference. A shared release cannot recycle
    /// either the data or its backing allocation.
    #[inline(always)]
    pub fn into_vacant(self) -> Option<(T, VacantStrong<T>)> {
        let payload = core::mem::ManuallyDrop::new(self).payload;
        // SAFETY: the count keeps the payload alive until the decrement.
        // Only the final owner moves the data and transfers the storage.
        unsafe {
            if payload.as_ref().rc.fetch_sub(1, Ordering::Release) != 1 { return None; }
            core::sync::atomic::fence(Ordering::Acquire);
            let data = ptr::addr_of!((*payload.as_ptr()).data).read();
            Some((data, VacantStrong(payload)))
        }
    }

    /// Allocate an optional owner. On failure, drop the supplied value
    /// normally and never construct a dangling StrongArc.
    #[inline]
    pub fn try_new(data: T) -> Option<Self> {
        let block = Global.allocate(Layout::new::<StrongArcPayload<T>>()).ok()?;
        let payload = block.cast::<StrongArcPayload<T>>();
        // The unique, aligned allocation above holds one complete payload.
        unsafe {
            payload.as_ptr().write(StrongArcPayload { data, rc: AtomicUsize::new(1) });
        }
        Some(Self { payload, alloc: Global })
    }
}

#[allow(unused, missing_docs)]
impl<T, A: Allocator + Clone> StrongArc<T, A> {
    pub fn new_in(data: T, alloc: A) -> Self {
        let mut ret = Self {
            payload: NonNull::dangling(),
            alloc,
        };
        ret.alloc_payload(data);
        ret
    }

    pub fn get_owners(&self) -> usize {
        unsafe {
            self.payload.as_ref().get_rc()
        }
    }

    pub fn emplace(&mut self, val: T) {
        let rc_ref = unsafe { &self.payload.as_ref().rc };
        let mut oval = rc_ref.load(Ordering::Acquire);
        loop {
            if oval == 1 {
                unsafe { 
                    self.payload.as_mut().data = val 
                };
                break;
            } else {
                match rc_ref.compare_exchange(
                    oval, oval-1,
                    Ordering::AcqRel, Ordering::Relaxed
                ) {
                    Ok(_) => {
                        core::sync::atomic::fence(Ordering::Release);
                        self.alloc_payload(val);
                        break;
                    }
                    Err(v) => oval = v
                }
            }
        }
    }

    fn alloc_payload(&mut self, data: T) {
        let layout = Layout::new::<StrongArcPayload<T>>();
        match self.alloc.allocate(layout) {
            Ok(p) => {
                let mut payload: NonNull<StrongArcPayload<T>> = p.cast();
                unsafe {
                    ptr::write(payload.as_ptr(), StrongArcPayload {
                        data,
                        rc: AtomicUsize::new(1)
                    });
                }
                self.payload = payload;
            },
            Err(_) => handle_alloc_error(layout)
        }
    }
}

impl<T, A: Allocator + Clone> Deref for StrongArc<T, A> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        unsafe { &self.payload.as_ref().data }
    }
}

impl<T, A: Allocator + Clone> DerefMut for StrongArc<T, A> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut self.payload.as_mut().data }
    }
}

impl<T, A: Allocator + Clone> Drop for StrongArc<T, A> {
    fn drop(&mut self) {
        let rc_ref = unsafe { &self.payload.as_ref().rc };
        if rc_ref.fetch_sub(1, Ordering::Release) == 1 {
            unsafe {
                core::sync::atomic::fence(Ordering::Acquire);
                ptr::drop_in_place(&mut self.payload.as_mut().data);
                self.alloc.deallocate(
                    self.payload.cast(),
                    Layout::new::<StrongArcPayload<T>>()
                );
            }
        }
    }
}
