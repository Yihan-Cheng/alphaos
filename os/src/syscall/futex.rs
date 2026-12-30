// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
use core::{hash::{BuildHasher, Hasher}, ops::DerefMut, sync::atomic::{AtomicU32, AtomicUsize, Ordering}, task::Waker, time::Duration};

use alloc::{collections::vec_deque::VecDeque, sync::Arc, vec::Vec};
use hal::{addr::{PhysAddr, VirtAddr}, println};
use hashbrown::HashMap;
use log::{info, warn};
use smoltcp::time;

use crate::{mm::{translate_uva_checked, vm::{PageFaultAccessType, UserVmSpaceHal}, UserPtrRaw}, processor::context::SumGuard, signal::{SigSet, SIGKILL, SIGSTOP}, sync::mutex::SpinNoIrqLock, task::{self, current_task, manager::TASK_MANAGER, task::TaskControlBlock}, timer::{self, clock::{CLOCK_DEVIATION, CLOCK_MONOTONIC, CLOCK_REALTIME}, ffi::TimeSpec, get_current_time_duration, timed_task::suspend_timeout}, utils::{suspend_now, SendWrapper}};

use super::{SysError, SysResult};

static ACTIVE_FUTEX_WAITERS: AtomicUsize = AtomicUsize::new(0);

const FUTEX_OP_SET: u32 = 0;
const FUTEX_OP_ADD: u32 = 1;
const FUTEX_OP_OR: u32 = 2;
const FUTEX_OP_ANDN: u32 = 3;
const FUTEX_OP_XOR: u32 = 4;
const FUTEX_OP_ARG_SHIFT: u32 = 8;

const FUTEX_OP_CMP_EQ: u32 = 0;
const FUTEX_OP_CMP_NE: u32 = 1;
const FUTEX_OP_CMP_LT: u32 = 2;
const FUTEX_OP_CMP_LE: u32 = 3;
const FUTEX_OP_CMP_GT: u32 = 4;
const FUTEX_OP_CMP_GE: u32 = 5;

pub(crate) fn may_have_waiters() -> bool {
    cfg!(feature = "smp") || ACTIVE_FUTEX_WAITERS.load(Ordering::Acquire) != 0
}

fn add_awaiter(fm: &mut FutexManager, task: &Arc<TaskControlBlock>, key: FutexHashKey, mask: u32)
    -> Result<(), SysError>
{
    // Publish sleep intent before checking pending signals. A signal
    // that arrived before publication cannot have notified this waiter.
    // Later senders see Interruptable and wake the task even mid-poll.
    task.set_interruptable();
    if task.signal_work.load(Ordering::Acquire) && task.with_mut_sig_manager(|s| {
        s.wake_sigs = !s.blocked_sigs | SigSet::SIGKILL | SigSet::SIGSTOP;
        s.check_pending_flag(s.wake_sigs & !s.ignored_sets())
    }) {
        task.set_running();
        return Err(SysError::EINTR);
    }
    fm.add_waiter(&key, FutexWaiter {
        tid: task.tid(),
        waker: task.waker().clone().unwrap(),
        mask,
    });
    Ok(())
}

fn resolve_key(uaddr_raw: usize, is_private: bool) -> Result<FutexHashKey, SysError> {
    let task = current_task().unwrap();
    let key = {
        let mut vm = task.get_vm_space().lock();
        if is_private {
            // All callers checked four-byte alignment. The whole word is
            // on one page, even for the last valid offset in that page.
            vm.ensure_read_page(uaddr_raw).map_err(|_| SysError::EFAULT)?;
            FutexHashKey::Private {
                mm: task.get_raw_vm_ptr(),
                vaddr: VirtAddr::from(uaddr_raw),
            }
        } else {
            let paddr = translate_uva_checked(
                &mut vm,
                VirtAddr::from(uaddr_raw),
                PageFaultAccessType::READ,
            )
            .ok_or(SysError::EFAULT)?;
            FutexHashKey::Shared { paddr }
        }
    };
    Ok(key)
}

fn wake_key(key: &FutexHashKey, val: u32) -> SysResult {
    if ACTIVE_FUTEX_WAITERS.load(Ordering::Acquire) == 0 {
        return Ok(0);
    }
    futex_manager().wake(key, val)
}

/// Fast synchronous futex path for plain WAKE and non-sleeping WAIT
/// (`*uaddr != val` with no timeout), avoiding the async `sys_futex` future.
pub(crate) fn try_fast(addr: usize, op: i32, val: u32, timeout_ptr: usize) -> Option<SysResult> {
    let base = op & !(FUTEX_PRIVATE_FLAG_BITMASK | FUTEX_CLOCK_REALTIME_BITMASK);
    let is_private = op & FUTEX_PRIVATE_FLAG_BITMASK != 0;
    let is_realtime = op & FUTEX_CLOCK_REALTIME_BITMASK != 0;
    if base == FutexOp::Wake as i32 && !is_realtime {
        if addr == 0 || addr & 3 != 0 {
            return Some(Err(SysError::EINVAL));
        }
        return Some(resolve_key(addr, is_private).and_then(|key| wake_key(&key, val)));
    }
    if is_untimed_wait(op, timeout_ptr) {
        if let Err(e) = check_wait(addr, is_private, val) {
            return Some(Err(e));
        }
    }
    None
}

#[inline]
pub(crate) fn is_untimed_wait(op: i32, timeout_ptr: usize) -> bool {
    let base = op & !(FUTEX_PRIVATE_FLAG_BITMASK | FUTEX_CLOCK_REALTIME_BITMASK);
    timeout_ptr == 0 && (base == FutexOp::Wait as i32 || base == FutexOp::WaitBitset as i32)
}

#[inline]
fn check_wait(addr: usize, private: bool, val: u32) -> Result<FutexHashKey, SysError> {
    if addr == 0 || addr & 3 != 0 {
        return Err(SysError::EINVAL);
    }
    let key = resolve_key(addr, private)?;
    let uaddr = unsafe { &*(addr as *const AtomicU32) };
    if uaddr.load(Ordering::Acquire) != val {
        return Err(SysError::EAGAIN);
    }
    Ok(key)
}

#[inline]
fn wait_mask(bitset: bool, val3: u32) -> Result<u32, SysError> {
    if !bitset { return Ok(FutexWaiter::FUTEX_BITSET_MATCH_ANY); }
    if val3 == 0 { return Err(SysError::EINVAL); }
    Ok(val3)
}

// An untimed UP wait only suspends once. Resolve the address once and
// enqueue before returning Pending. No user reference survives the wait.
#[cfg(not(feature = "smp"))]
pub(crate) fn start_wait(task: &Arc<TaskControlBlock>, addr: usize, op: i32, val: u32, val3: u32)
    -> Result<FutexHashKey, SysError>
{
    let key = check_wait(addr, op & FUTEX_PRIVATE_FLAG_BITMASK != 0, val)?;
    let base = op & !(FUTEX_PRIVATE_FLAG_BITMASK | FUTEX_CLOCK_REALTIME_BITMASK);
    // Preserve try_fast's mismatch check before the bitset check.
    let mask = wait_mask(base == FutexOp::WaitBitset as i32, val3)?;
    let mut fm = futex_manager();
    // SAFETY: check_wait resolved this aligned word in the current VM.
    // On UP no other task can change that mapping before this load.
    let uaddr = unsafe { &*(addr as *const AtomicU32) };
    if uaddr.load(Ordering::Acquire) != val {
        return Err(SysError::EAGAIN);
    }
    add_awaiter(&mut fm, task, key, mask)?;
    Ok(key)
}

// A concurrent wake wins over an interrupt. remove_waiter can also
// find a waiter that has moved to a different key via FUTEX_REQUEUE.
#[inline]
pub(crate) fn finish_wait(task: &TaskControlBlock, key: FutexHashKey) -> SysResult {
    if task.signal_work.load(Ordering::Acquire) {
        let mut fm = futex_manager();
        let interrupted = task.with_sig_manager(|s| {
            let wake_up_sigs = !s.blocked_sigs & !s.ignored_sets();
            s.check_pending_flag(wake_up_sigs)
        });
        if interrupted {
            task.set_running();
            if fm.remove_waiter(&key, task.tid()).is_none() {
                return Ok(0);
            }
            log::debug!("[sys_futex] Woken by signal");
            return Err(SysError::EINTR);
        }
    }
    // A poll may originate from a stale task notification rather than
    // FUTEX_WAKE. A spurious return is legal, but leaving the old waiter
    // queued can consume a later wake. The single-waiter join case has
    // already removed its waiter and never takes this lock.
    if ACTIVE_FUTEX_WAITERS.load(Ordering::Acquire) != 0 {
        futex_manager().remove_waiter(&key, task.tid());
    }
    log::debug!("[sys_futex] woken at {:?}", key);
    task.set_running();
    Ok(0)
}

/// get futex
#[allow(unused_variables)]
pub async fn sys_futex(
    uaddr_raw: usize, mut futex_op: i32, val: u32,
    timeout: SendWrapper<*const TimeSpec>, // or val2: u32
    uaddr2_raw: usize, val3: u32
) -> SysResult {
    if uaddr_raw == 0 || (uaddr_raw & 0x3) != 0 {
        return Err(SysError::EINVAL);
    }
    let _sum = SumGuard::new();
    let task = current_task().unwrap();
    let is_private = futex_op & FUTEX_PRIVATE_FLAG_BITMASK != 0;
    let is_realtime = futex_op & FUTEX_CLOCK_REALTIME_BITMASK != 0;
    futex_op &= !(FUTEX_PRIVATE_FLAG_BITMASK | FUTEX_CLOCK_REALTIME_BITMASK);

    let futex_op = FutexOp::from(futex_op);
    if is_realtime && !matches!(futex_op, FutexOp::Wait | FutexOp::WaitBitset) {
        return Err(SysError::ENOSYS);
    }

    let key = resolve_key(uaddr_raw, is_private)?;
    let uaddr = unsafe { &*(uaddr_raw as *const AtomicU32) };

    log::debug!("[sys_futex] task {}, futexop {:?}", task.tid(), futex_op);
    match futex_op {
        FutexOp::Wait | FutexOp::WaitBitset => {
            // The processor's current slot changes across a suspension.
            let task = task.clone();
            log::debug!("[sys_futex] task {} wait at {:?}", task.tid(), key);
            let mask = wait_mask(futex_op == FutexOp::WaitBitset, val3)?;

            let timeout_dur = if !timeout.0.is_null() {
                let ts = *UserPtrRaw::new(timeout.0)
                    .ensure_read(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?
                    .to_ref();
                if !ts.is_valid() {
                    return Err(SysError::EINVAL);
                }
                let d: Duration = ts.into();
                Some(d)
            } else {
                None
            };

            if let Some(raw_timeout) = timeout_dur {
                let dur;
                {
                    if uaddr.load(Ordering::Acquire) != val {
                        return Err(SysError::EAGAIN);
                    }
                    let mut fm = futex_manager();
                    if uaddr.load(Ordering::Acquire) != val {
                        return Err(SysError::EAGAIN);
                    }
                    if futex_op == FutexOp::WaitBitset {
                        let clock = if is_realtime { CLOCK_REALTIME } else { CLOCK_MONOTONIC };
                        let offset = unsafe { CLOCK_DEVIATION[clock] };
                        let cur = get_current_time_duration().saturating_add(offset);
                        if raw_timeout <= cur {
                            return Err(SysError::ETIMEOUT);
                        }
                        dur = raw_timeout - cur;
                    } else {
                        if raw_timeout.is_zero() {
                            return Err(SysError::ETIMEOUT);
                        }
                        dur = raw_timeout;
                    }
                    add_awaiter(&mut fm, &task, key, mask)?;
                }
                let rem = suspend_timeout(&task, dur).await;
                let mut fm = futex_manager();
                if rem.is_zero() {
                    task.set_running();
                    if fm.remove_waiter(&key, task.tid()).is_none() {
                        return Ok(0);
                    }
                    log::debug!("[sys_futex] Woken by timeout");
                    return Err(SysError::ETIMEOUT);
                }
            } else {
                {
                    if uaddr.load(Ordering::Acquire) != val {
                        return Err(SysError::EAGAIN);
                    }
                    let mut fm = futex_manager();
                    if uaddr.load(Ordering::Acquire) != val {
                        return Err(SysError::EAGAIN);
                    }
                    add_awaiter(&mut fm, &task, key, mask)?;
                }
                suspend_now().await;
            }
            finish_wait(&task, key)
        }
        FutexOp::Wake => wake_key(&key, val),
        FutexOp::Fd => {
            return Err(SysError::EINVAL);
        }
        FutexOp::Requeue => {
            if uaddr2_raw == 0 || (uaddr2_raw & 0x3) != 0 {
                return Err(SysError::EINVAL);
            }
            let new_key = if is_private {
                FutexHashKey::Private {
                    mm: task.get_raw_vm_ptr(),
                    vaddr: uaddr2_raw.into(),
                }
            } else {
                let paddr = task.with_mut_vm_space(|vm| {
                    translate_uva_checked(
                        vm,
                        uaddr2_raw.into(),
                        PageFaultAccessType::READ,
                    )
                    .ok_or(SysError::EFAULT)
                })?;
                FutexHashKey::Shared { paddr }
            };
            let n_req = (timeout.0 as usize) & (u32::MAX as usize);
            let mut fm = futex_manager();
            let n_woke = fm.wake(&key, val)?;
            let n_requeued = fm.requeue_waiters(key, new_key, n_req)?;
            Ok(n_woke + n_requeued)
        }
        FutexOp::CmpRequeue => {
            if uaddr2_raw == 0 || (uaddr2_raw & 0x3) != 0 {
                return Err(SysError::EINVAL);
            }
            let new_key = if is_private {
                FutexHashKey::Private {
                    mm: task.get_raw_vm_ptr(),
                    vaddr: uaddr2_raw.into(),
                }
            } else {
                let paddr = task.with_mut_vm_space(|vm| {
                    translate_uva_checked(
                        vm,
                        uaddr2_raw.into(),
                        PageFaultAccessType::READ,
                    )
                    .ok_or(SysError::EFAULT)
                })?;
                FutexHashKey::Shared { paddr }
            };
            let n_req = (timeout.0 as usize) & (u32::MAX as usize);
            let mut fm = futex_manager();
            if uaddr.load(Ordering::Acquire) != val3 {
                return Err(SysError::EAGAIN);
            }
            let n_woke = fm.wake(&key, val)?;
            let n_requeued = fm.requeue_waiters(key, new_key, n_req)?;
            Ok(n_woke + n_requeued)
        }
        FutexOp::WakeOp => {
            info!("[sys_futex] wake op");
            if uaddr2_raw == 0 || (uaddr2_raw & 0x3) != 0 {
                return Err(SysError::EINVAL);
            }
            {
                let mut vm = task.get_vm_space().lock();
                UserPtrRaw::new(uaddr2_raw as *mut AtomicU32)
                    .ensure_write(&mut vm)
                    .ok_or(SysError::EFAULT)?;
            }
            let uaddr2 = unsafe { &*(uaddr2_raw as *mut AtomicU32) };
            let key2 = if is_private {
                FutexHashKey::Private {
                    mm: task.get_raw_vm_ptr(),
                    vaddr: VirtAddr::from(uaddr2_raw),
                }
            } else {
                let paddr = task.with_mut_vm_space(|vm| {
                    translate_uva_checked(
                        vm,
                        VirtAddr::from(uaddr2_raw),
                        PageFaultAccessType::WRITE,
                    )
                    .ok_or(SysError::EFAULT)
                })?;
                FutexHashKey::Shared { paddr }
            };

            let val2 = timeout.0 as usize as u32;
            let op = (val3 >> 28) & 0xF;
            let cmp = (val3 >> 24) & 0xF;
            let oparg = (val3 >> 12) & 0xFFF;
            let cmparg = val3 & 0xFFF;

            let actual_oparg = if (op & FUTEX_OP_ARG_SHIFT) != 0 {
                if oparg >= 32 {
                    return Err(SysError::EINVAL);
                }
                1u32 << oparg
            } else {
                oparg
            };

            let mut fm = futex_manager();
            let mut spin_times = 0;
            let mut oldval = uaddr2.load(Ordering::Acquire);
            loop {
                let newval = match op & 0x7 {
                    FUTEX_OP_SET => actual_oparg,
                    FUTEX_OP_ADD => oldval.wrapping_add(actual_oparg),
                    FUTEX_OP_OR => oldval | actual_oparg,
                    FUTEX_OP_ANDN => oldval & !actual_oparg,
                    FUTEX_OP_XOR => oldval ^ actual_oparg,
                    _ => return Err(SysError::ENOSYS),
                };
                match uaddr2.compare_exchange(
                    oldval,
                    newval,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(v) => oldval = v,
                }
                if spin_times > 100000 {
                    log::warn!("[sys_futex] cas busy");
                    return Err(SysError::EBUSY);
                }
                spin_times += 1;
            }
            let n_woke1 = fm.wake(&key, val)?;

            let check = match cmp {
                FUTEX_OP_CMP_EQ => oldval == cmparg,
                FUTEX_OP_CMP_NE => oldval != cmparg,
                FUTEX_OP_CMP_GE => oldval >= cmparg,
                FUTEX_OP_CMP_GT => oldval > cmparg,
                FUTEX_OP_CMP_LE => oldval <= cmparg,
                FUTEX_OP_CMP_LT => oldval < cmparg,
                _ => return Err(SysError::ENOSYS),
            };

            let n_woke2 = if check {
                fm.wake(&key2, val2)?
            } else {
                0
            };

            Ok(n_woke1 + n_woke2)
        }
        FutexOp::WakeBitset => {
            if val3 == 0 {
                return Err(SysError::EINVAL);
            }
            let n_wake = futex_manager().wake_bitset(&key, val, val3)?;
            return Ok(n_wake);
        }
        _ => {
            log::warn!("unimplemented futexop {:?}", futex_op);
            Err(SysError::ENOSYS)
        }
    }
}

/// Futex Operatoion
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FutexOp {
    /// Returns 0 if the caller was woken up.  Note that a wake-up
    /// can also be caused by common futex usage patterns in
    /// unrelated code that happened to have previously used the
    /// futex word's memory location (e.g., typical futex-based
    /// implementations of Pthreads mutexes can cause this under
    /// some conditions).  Therefore, callers should always
    /// conservatively assume that a return value of 0 can mean a
    /// spurious wake-up, and use the futex word's value (i.e., the
    /// user-space synchronization scheme) to decide whether to
    /// continue to block or not.
    Wait = 0,
    /// Returns the number of waiters that were woken up.
    Wake = 1,
    /// Returns the new file descriptor associated with the futex.
    Fd = 2,
    /// Returns the number of waiters that were woken up.
    Requeue = 3,
    /// First checks whether the location uaddr still contains the value
    /// `val3`. If not, the operation fails with the error EAGAIN.
    /// Otherwise, the operation wakes up a maximum of `val` waiters
    /// that are waiting on the futex at `uaddr`. If there are more
    /// than `val` waiters, then the remaining waiters are removed
    /// from the wait queue of the source futex at `uaddr` and added
    /// to the wait queue  of  the  target futex at `uaddr2`.  The
    /// `val2` argument specifies an upper limit on the
    /// number of waiters that are requeued to the futex at `uaddr2`.
    CmpRequeue = 4,
    /// 
    WakeOp = 5,
    ///
    LockPi = 6,
    ///
    UnlockPi = 7,
    ///
    TryLockPi = 8,
    ///
    WaitBitset = 9,
    ///
    WakeBitset = 10,
    ///
    WaitBitsetPi = 11,
    ///
    Undefined = 12,
}

const FUTEX_PRIVATE_FLAG_BITMASK: i32 = 0x80;
const FUTEX_CLOCK_REALTIME_BITMASK: i32 = 0x100;

impl From<i32> for FutexOp {
    fn from(value: i32) -> Self {
        match value {
            0 => FutexOp::Wait,
            1 => FutexOp::Wake,
            2 => FutexOp::Fd,
            3 => FutexOp::Requeue,
            4 => FutexOp::CmpRequeue,
            5 => FutexOp::WakeOp,
            6 => FutexOp::LockPi,
            7 => FutexOp::UnlockPi,
            8 => FutexOp::TryLockPi,
            9 => FutexOp::WaitBitset,
            10 => FutexOp::WakeBitset,
            11 => FutexOp::WaitBitsetPi,
            _ => FutexOp::Undefined,
        }
    }
}


/// futex hash key
#[allow(missing_docs, unused)]
#[derive(Debug, Hash, PartialEq, PartialOrd, Eq, Copy, Clone)]
pub enum FutexHashKey {
    Shared { paddr: PhysAddr },
    Private { mm: usize, vaddr: VirtAddr },
}

///
pub static FUTEX_MANAGER: crate::sync::mutex::SpinLock<FutexManager> =
    crate::sync::mutex::SpinLock::new(FutexManager::new());

///
pub fn futex_manager() -> impl DerefMut<Target = FutexManager> {
    FUTEX_MANAGER.lock()
}


type Tid = usize;

#[derive(Debug)]
#[allow(missing_docs, unused)]
pub struct FutexWaiter {
    pub tid: Tid,
    pub waker: Waker,
    pub mask: u32,
}

#[allow(missing_docs, unused)]
impl FutexWaiter {

    const FUTEX_BITSET_MATCH_ANY: u32 = 0xFFFF_FFFF;

    pub fn wake(self) {
        self.waker.wake();
    }
}


///
pub struct XorHasher {
    res: u64,
}

impl Hasher for XorHasher {
    fn finish(&self) -> u64 {
        self.res
    }

    fn write(&mut self, bytes: &[u8]) {
        for x in bytes.chunks(8) {
            let mut t = 0;
            for &i in x {
                t = (t << 8usize) | (i as u64);
            }
            self.res = self.res ^ 31 + t;
        }
    }
}

/// 
pub struct FutexHashKeyBuilder;

impl BuildHasher for FutexHashKeyBuilder {
    type Hasher = XorHasher;

    fn build_hasher(&self) -> Self::Hasher {
        XorHasher { res: 114514 }
    }
}

// One live TID has at most one outstanding futex wait. Index only
// the hashed queues, under the existing manager lock. Successful wakes
// can then finish without scanning the other waiters on the same key
// followed by a full search for a possibly requeued task.
// One bit per TID fits many more sleepers than a page of task pointers.
// Bound the shared bitmap to one page even when the task table overflows.
const TID_WORDS: usize = crate::config::PAGE_SIZE / size_of::<usize>();
struct QueuedTids([usize; TID_WORDS]);

impl QueuedTids {
    #[inline]
    fn insert(&mut self, tid: Tid) {
        if let Some(word) = self.0.get_mut(tid / usize::BITS as usize) {
            let bit = 1usize << (tid % usize::BITS as usize);
            debug_assert_eq!(*word & bit, 0);
            *word |= bit;
        }
    }

    #[inline]
    fn remove(&mut self, tid: Tid) {
        if let Some(word) = self.0.get_mut(tid / usize::BITS as usize) {
            let bit = 1usize << (tid % usize::BITS as usize);
            debug_assert_ne!(*word & bit, 0);
            *word &= !bit;
        }
    }

    #[inline]
    fn may_contain(&self, tid: Tid) -> bool {
        // Higher TIDs keep the original search and removal rules.
        self.0.get(tid / usize::BITS as usize)
            .is_none_or(|word| *word & (1usize << (tid % usize::BITS as usize)) != 0)
    }
}

#[allow(missing_docs, unused)]
pub struct FutexManager {
    // Exclusive representations: either one sleeper here, or every
    // sleeper in the queues. This lets a single join skip the hash
    // table entirely without allowing a newer waiter to jump the FIFO.
    single: Option<(FutexHashKey, FutexWaiter)>,
    queued: QueuedTids,
    futexs: HashMap<FutexHashKey, VecDeque<FutexWaiter>, FutexHashKeyBuilder>,
    // Recycle small empty waiter queues across contended wait/wake cycles.
    spare: Vec<VecDeque<FutexWaiter>>,
}

#[allow(missing_docs, unused)]
impl FutexManager {
    pub const fn new() -> Self {
        Self {
            single: None,
            queued: QueuedTids([0; TID_WORDS]),
            futexs: HashMap::with_hasher(FutexHashKeyBuilder),
            spare: Vec::new(),
        }
    }

    #[inline]
    pub fn add_waiter(&mut self, key: &FutexHashKey, waiter: FutexWaiter) {
        if self.single.is_none() && self.futexs.is_empty() {
            self.single = Some((*key, waiter));
        } else {
            self.enqueue(key, waiter);
        }
        ACTIVE_FUTEX_WAITERS.fetch_add(1, Ordering::Release);
    }

    #[inline(never)]
    fn enqueue(&mut self, key: &FutexHashKey, waiter: FutexWaiter) {
        if let Some((first_key, first)) = self.single.take() {
            debug_assert!(self.futexs.is_empty());
            let mut queue = self.spare.pop().unwrap_or_default();
            self.queued.insert(first.tid);
            queue.push_back(first);
            self.futexs.insert(first_key, queue);
        }
        self.queued.insert(waiter.tid);
        let spare = &mut self.spare;
        self.futexs.entry(*key)
            .or_insert_with(|| spare.pop().unwrap_or_default())
            .push_back(waiter);
    }

    fn remove_empty_queue(&mut self, key: &FutexHashKey) {
        if let Some(queue) = self.futexs.remove(key) {
            debug_assert!(queue.is_empty());
            if queue.capacity() > 0 && queue.capacity() <= 16 && self.spare.len() < 16 {
                self.spare.push(queue);
            }
        }
    }

    // Called by the blocked thread itself on timeout or interruption.
    // A waiter can move through multiple REQUEUEs before this cleanup.
    // Only a successful wake/removal may turn a concurrent timeout into
    // success. A live TID has at most one outstanding futex wait.
    fn remove_waiter(&mut self, key: &FutexHashKey, tid: Tid) -> Option<FutexWaiter> {
        if let Some((_, waiter)) = &self.single {
            if waiter.tid != tid { return None; }
            ACTIVE_FUTEX_WAITERS.fetch_sub(1, Ordering::Release);
            return self.single.take().map(|(_, waiter)| waiter);
        }
        if !self.queued.may_contain(tid) { return None; }
        let (actual, position) = match self.futexs.get(key)
            .and_then(|queue| queue.iter().position(|w| w.tid == tid))
        {
            Some(position) => (*key, position),
            None => self.find_requeued(key, tid)?,
        };
        let queue = self.futexs.get_mut(&actual)?;
        let removed = queue.remove(position)?;
        self.queued.remove(removed.tid);
        ACTIVE_FUTEX_WAITERS.fetch_sub(1, Ordering::Release);
        if queue.is_empty() { self.remove_empty_queue(&actual); }
        Some(removed)
    }

    // The manager stays locked, so a moved waiter cannot be woken or
    // transferred again between lookup and removal. Keep this search
    // off every successful WAKE and the ordinary timeout path.
    #[cold]
    fn find_requeued(&self, original: &FutexHashKey, tid: Tid) -> Option<(FutexHashKey, usize)> {
        self.futexs.iter().find_map(|(key, queue)| {
            if key == original { return None; }
            let position = queue.iter().position(|w| w.tid == tid)?;
            Some((*key, position))
        })
    }

    #[inline]
    fn wake_single(&mut self, key: &FutexHashKey, n: u32, mask: u32) -> Option<SysResult> {
        let (saved, waiter) = self.single.as_ref()?;
        if n == 0 || saved != key || mask & waiter.mask == 0 {
            return Some(Ok(0));
        }
        let (_, waiter) = self.single.take().unwrap();
        ACTIVE_FUTEX_WAITERS.fetch_sub(1, Ordering::Release);
        waiter.wake();
        Some(Ok(1))
    }

    #[inline]
    pub fn wake(&mut self, key: &FutexHashKey, n: u32) -> SysResult {
        if let Some(result) = self.wake_single(key, n, FutexWaiter::FUTEX_BITSET_MATCH_ANY) {
            return result;
        }
        self.wake_queued(key, n)
    }

    #[inline(never)]
    fn wake_queued(&mut self, key: &FutexHashKey, n: u32) -> SysResult {
        if let Some(waiters) = self.futexs.get_mut(key) {
            let n = core::cmp::min(n as usize, waiters.len());
            if n > 0 {
                ACTIVE_FUTEX_WAITERS.fetch_sub(n, Ordering::Release);
            }
            for _ in 0..n {
                let waiter = waiters.pop_front().unwrap();
                self.queued.remove(waiter.tid);
                log::debug!("[futex_wake] task {} has been woken at {:?}", waiter.tid, key);
                waiter.wake();
            }
            if waiters.is_empty() {
                self.remove_empty_queue(key);
            }
            Ok(n as isize)
        } else {
            log::debug!("can not find key {key:?}");
            Ok(0)
        }
    }

    pub fn wake_bitset(&mut self, key: &FutexHashKey, n: u32, mask: u32) -> SysResult {
        if let Some(result) = self.wake_single(key, n, mask) { return result; }
        if mask == FutexWaiter::FUTEX_BITSET_MATCH_ANY {
            return self.wake_queued(key, n);
        }
        if let Some(waiters) = self.futexs.get_mut(key) {
            let mut count = 0;
            let max_count = n as usize;
            let mut i = 0;
            while i < waiters.len() && count < max_count {
                if (waiters[i].mask & mask) != 0 {
                    let waiter = waiters.remove(i).unwrap();
                    self.queued.remove(waiter.tid);
                    waiter.wake();
                    count += 1;
                } else {
                    i += 1;
                }
            }
            if count > 0 {
                ACTIVE_FUTEX_WAITERS.fetch_sub(count, Ordering::Release);
            }
            if waiters.is_empty() {
                self.remove_empty_queue(key);
            }
            Ok(count as isize)
        } else {
            log::debug!("can not find key {key:?}");
            Ok(0)
        }
    }

    pub fn requeue_waiters(
        &mut self,
        old: FutexHashKey,
        new: FutexHashKey,
        n_req: usize,
    ) -> SysResult {
        if old == new || n_req == 0 {
            return Ok(0);
        }
        if let Some((key, _)) = &mut self.single {
            if *key != old { return Ok(0); }
            *key = new;
            return Ok(1);
        }
        // REQUEUE changes keys only. No waiter leaves the hashed queues.
        let Some(mut old_waiters) = self.futexs.remove(&old) else {
            log::debug!("[futex] no waiters in key {:?}", old);
            return Ok(0);
        };
        let n = core::cmp::min(n_req, old_waiters.len());
        if n == old_waiters.len() && !self.futexs.contains_key(&new) {
            self.futexs.insert(new, old_waiters);
            return Ok(n as isize);
        }
        if n > 0 {
            if let Some(new_waiters) = self.futexs.get_mut(&new) {
                for _ in 0..n {
                    new_waiters.push_back(old_waiters.pop_front().unwrap());
                }
            } else {
                let mut new_waiters = VecDeque::with_capacity(n);
                for _ in 0..n {
                    new_waiters.push_back(old_waiters.pop_front().unwrap());
                }
                self.futexs.insert(new, new_waiters);
            }
        }

        if !old_waiters.is_empty() {
            self.futexs.insert(old, old_waiters);
        }

        Ok(n as isize)
    }
}

/// Per-lock list entry - embedded in user-space locks, somewhere close
/// to the futex field. (Note: user-space uses a double-linked list to
/// achieve O(1) list add and remove, but the kernel only needs to know
/// about the forward link)
/// 
/// NOTE: this structure is part of the syscall ABI, and must not be
/// changed.
#[derive(Clone)]
#[repr(C)]
pub struct RobustList {
    ///
	pub next: UserPtrRaw<RobustList>
}

/// Robust List Head
#[derive(Clone)]
#[repr(C)]
pub struct RobustListHead {
    /// The head of the list. Points back to itself if empty:
    pub list: RobustList,
    /// This relative offset is set by user-space, it gives the kernel
	/// the relative position of the futex field to examine. This way
	/// we keep userspace flexible, to freely shape its data-structure,
	/// without hardcoding any particular offset into the kernel:
    pub futex_offset: usize,
	/// The death of the thread may race with userspace setting
	/// up a lock's links. So to handle this race, userspace first
	/// sets this field to the address of the to-be-taken lock,
	/// then does the lock acquire, and then adds itself to the
	/// list, and then clears this field. Hence the kernel will
	/// always have full knowledge of all locks that the thread
	/// _might_ have taken. We check the owner TID in any case,
	/// so only truly owned locks will be handled.
    pub list_op_pending: UserPtrRaw<RobustList>,
}

/// Are there any waiters for this robust futex:
#[allow(unused)]
pub const FUTEX_WAITERS: u32 = 0x8000_0000;

/// The kernel signals via this bit that a thread holding a futex
/// has exited without unlocking the futex. The kernel also does
/// a FUTEX_WAKE on such futexes, after setting the bit, to wake
/// up any possible waiters:
pub const FUTEX_OWNER_DIED: u32 = 0x4000_0000;

/// The rest of the robust-futex field is for the TID:
pub const FUTEX_TID_MASK: u32 = 0x3fff_ffff;

/// get robust list
#[allow(unused_variables)]
pub fn sys_get_robust_list(
    pid: i32, head_ptr: *mut *mut RobustListHead, len_ptr: *mut usize
) -> SysResult {
    if pid < 0 {
        return Err(SysError::EINVAL);
    }
    let cur_task = current_task().cloned().unwrap();
    let task = if pid != 0 {
        TASK_MANAGER.get_task(pid as usize).ok_or(SysError::ESRCH)?
    } else {
        cur_task.clone()
    };
    let _sum = SumGuard::new();
    let robust_val = unsafe { task.robust.exclusive_access().to_raw_ptr_unchecked() };
    let mut vm = cur_task.get_vm_space().lock();
    UserPtrRaw::new(head_ptr)
        .ensure_write(&mut vm)
        .ok_or(SysError::EFAULT)?
        .write(robust_val);
    UserPtrRaw::new(len_ptr)
        .ensure_write(&mut vm)
        .ok_or(SysError::EFAULT)?
        .write(size_of::<RobustListHead>());
    Ok(0)
}

/// set robust list
#[allow(unused_variables)]
pub fn sys_set_robust_list(head: *mut RobustListHead, len: usize) -> SysResult {
    if len != size_of::<RobustListHead>() {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    log::debug!("[sys_set_robust_list] set task {} robust to {:#x}", task.tid(), head as usize);
    task.robust.exclusive_access().reset(head);
    Ok(0)
}
