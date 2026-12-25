//!Implementation of [`PidAllocator`]
use crate::sync::UPSafeCell;
use alloc::vec::Vec;
use lazy_static::*;
use crate::sync::mutex::SpinNoIrqLock;

use super::INITPROC_PID;

///each task owns unique TaskId
pub type Tid = usize;
/// each process owns unique Pid
pub type Pid = Tid;
/// main thread' tid of a thread group
pub type PGid = Tid;
///Tid Allocator struct
pub struct TidAllocator {
    current: usize,
    recycled: Vec<usize>,
    // One membership bit per issued ID. Provisioned on first issue,
    // so the duplicate check in Drop never grows or scans a list.
    free_bits: Vec<usize>,
}

impl TidAllocator {
    ///Create an empty `TidAllocator`
    pub fn new() -> Self {
        TidAllocator {
            current: INITPROC_PID,
            recycled: Vec::new(),
            free_bits: Vec::new(),
        }
    }
    ///Allocate a tid
    pub fn alloc(&mut self) -> TidHandle {
        if let Some(tid) = self.recycled.pop() {
            let (word, bit) = Self::slot(tid);
            debug_assert_ne!(self.free_bits[word] & bit, 0);
            self.free_bits[word] &= !bit;
            TidHandle(tid)
        } else {
            let tid = self.current;
            if Self::slot(tid).0 == self.free_bits.len() {
                self.free_bits.push(0);
            }
            self.current += 1;
            TidHandle(tid)
        }
    }

    #[inline]
    fn slot(tid: Tid) -> (usize, usize) {
        let width = usize::BITS as usize;
        (tid / width, 1usize << (tid % width))
    }

    /// Return each ID exactly once, retaining the existing reuse order.
    pub fn dealloc(&mut self, pid: usize) {
        assert!((INITPROC_PID..self.current).contains(&pid));
        let (word, bit) = Self::slot(pid);
        assert_eq!(self.free_bits[word] & bit, 0, "pid {} has been deallocated!", pid);
        self.free_bits[word] |= bit;
        self.recycled.push(pid);
    }
}

lazy_static! {
    pub static ref TID_ALLOCATOR: SpinNoIrqLock<TidAllocator> =
    SpinNoIrqLock::new(TidAllocator::new()) ;
}
///Bind pid lifetime to `PidHandle`
pub struct TidHandle(pub usize);

impl Drop for TidHandle {
    fn drop(&mut self) {
        //println!("drop pid {}", self.0);
        TID_ALLOCATOR.lock().dealloc(self.0);
    }
}
///Allocate a pid from PID_ALLOCATOR
pub fn tid_alloc() -> TidHandle {
    TID_ALLOCATOR.lock().alloc()
}

/// Tid address which may be set by `set_tid_address` syscall.
pub struct TidAddress {
    /// When set, when spawning a new thread, the kernel sets the thread's tid
    /// to this address.
    pub set_child_tid: Option<usize>,
    /// When set, when the thread exits, the kernel sets the thread's tid to
    /// this address, and wake up a futex waiting on this address.
    pub clear_child_tid: Option<usize>,
}

impl TidAddress {
    pub const fn new() -> Self {
        Self {
            set_child_tid: None,
            clear_child_tid: None,
        }
    }
}

