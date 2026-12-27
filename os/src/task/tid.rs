// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//!Implementation of [`PidAllocator`]
use alloc::vec::Vec;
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
    // Keep the LIFO top inline. It is outside both recycled and
    // free_bits and is checked separately for double releases.
    top: Option<usize>,
    recycled: Vec<usize>,
    // One membership bit per issued ID. Provisioned on first issue,
    // so the duplicate check in Drop never grows or scans a list.
    free_bits: Vec<usize>,
}

impl TidAllocator {
    ///Create an empty `TidAllocator`
    pub const fn new() -> Self {
        TidAllocator {
            current: INITPROC_PID,
            top: None,
            recycled: Vec::new(),
            free_bits: Vec::new(),
        }
    }
    ///Allocate a tid
    #[inline]
    pub fn alloc(&mut self) -> TidHandle {
        if let Some(tid) = self.top.take() {
            return TidHandle(tid);
        }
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
    #[inline]
    pub fn dealloc(&mut self, pid: usize) {
        assert!((INITPROC_PID..self.current).contains(&pid));
        let (word, bit) = Self::slot(pid);
        assert!(self.top != Some(pid) && self.free_bits[word] & bit == 0,
            "pid {} has been deallocated!", pid);
        if let Some(previous) = self.top.replace(pid) {
            let (word, bit) = Self::slot(previous);
            self.free_bits[word] |= bit;
            self.recycled.push(previous);
        }
    }
}

static TID_ALLOCATOR: SpinNoIrqLock<TidAllocator> = SpinNoIrqLock::new(TidAllocator::new());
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

