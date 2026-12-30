// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: virtio-drivers 0.9.0 (see Cargo.lock and THIRD_PARTY.md).
//!Implementation of [`TaskControlBlock`]
//! 
#![allow(missing_docs)]

use super::fs::FdTable;
use super::manager::{PROCESS_GROUP_MANAGER, TASK_MANAGER};
use super::{tid_alloc, schedule, INITPROC};
use crate::fs::devfs::tty::TTY;
use crate::processor::context::{EnvContext,SumGuard};
use crate::fs::vfs::{Dentry, DCACHE};
use crate::fs::{Stdin, Stdout, vfs::File};
use crate::mm::{copy_out_str, translate_uva_checked, UserPtr, UserPtrRaw, UserPtrRead, UserVmSpace, KVMSPACE};
use crate::processor::processor::{current_processor, PROCESSORS};
#[cfg(feature = "smp")]
use crate::processor::schedule::TaskLoadTracker;
use crate::sync::mutex::spin_mutex::MutexGuard;
use crate::sync::mutex::{MutexSupport, SpinNoIrq, SpinNoIrqLock};
use crate::sync::UPSafeCell;
use crate::syscall::futex::{futex_manager, FutexHashKey, RobustList, RobustListHead, FUTEX_OWNER_DIED, FUTEX_TID_MASK, FUTEX_WAITERS};
use crate::syscall::process::CloneFlags;
use crate::signal::{KSigAction, SigInfo, SigManager, SigSet, SIGCHLD, SIGKILL, SIGSTOP};
use crate::syscall::SysError;
use crate::task::{current_task, INITPROC_PID};
use crate::task::utils::user_stack_init;

use crate::timer::recoder::TimeRecorder;
use crate::timer::timer::{ITimer, PosixTimer, TimerId};
use crate::utils::{get_waker, suspend_forever, SendWrapper};
use alloc::collections::btree_map::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::{fmt, format, task, vec};
use alloc::vec::Vec;
use hal::addr::{PhysAddrHal, PhysPageNum, PhysPageNumHal, VirtAddr, VirtAddrHal, VirtPageNumHal};
use hal::constant::{Constant, ConstantsHal};
use hal::instruction::{Instruction, InstructionHal};
use hal::pagetable::PageTableHal;
use hal::trap::{TrapContext, TrapContextHal};
use hal::println;
use xmas_elf::reader::Reader;
use crate::mm::vm::{self, PageFaultAccessType, UserVmSpaceHal};
use hal::signal::*;
use alloc::slice;
use alloc::{vec::*, string::String, };
use virtio_drivers::PAGE_SIZE;
use core::any::Any;
use core::arch::global_asm;
use core::ops::Deref;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicU32};
use core::time::Duration;
use core::{
    ptr::slice_from_raw_parts_mut,
    sync::atomic::{AtomicI32, AtomicUsize, Ordering},
    ops::DerefMut,
    cell::RefMut,
    task::Waker,
};
use crate::{generate_atomic_accessors, generate_option_with_methods, generate_state_methods, generate_upsafecell_accessors, generate_with_methods};
use log::*;
use super::tid::{PGid, Pid, Tid, TidAddress, TidHandle};
pub const SCHED_OTHER: i32 = 0;
pub const SCHED_FIFO: i32 = 1;
pub const SCHED_RR: i32 = 2;
const SCHED_RESET_ON_FORK: i32 = 0x4000_0000;

/// pack Arc<Spin> into a struct
pub type Shared<T> = Arc<SpinNoIrqLock<T>>;

/// pack Option<Arc<Spin> into a struct
pub type SharedOption<T> = Option<Arc<SpinNoIrqLock<T>>>;

/// new a shared object
pub fn new_shared<T>(data: T) -> Shared<T> {
    Arc::new(SpinNoIrqLock::new(data))
}
/// new a shared option object
pub fn new_shared_option<T>(data: Option<T>) -> SharedOption<T> {
    if let Some(data) = data {
        Some(Arc::new(SpinNoIrqLock::new(data)))
    } else {
        None
    }
}

// CLONE_FS shares both fields independently of CLONE_THREAD and
// CLONE_FILES. They always have the same allocation lifetime.
pub(crate) struct FsContext {
    pub(crate) cwd: crate::sync::mutex::SpinLock<Arc<dyn Dentry>>,
    pub(crate) umask: crate::sync::mutex::SpinLock<u32>,
}

impl FsContext {
    #[inline]
    fn new(cwd: Arc<dyn Dentry>, umask: u32) -> Self {
        Self {
            cwd: crate::sync::mutex::SpinLock::new(cwd),
            umask: crate::sync::mutex::SpinLock::new(umask),
        }
    }
}

// These fields have precisely the same ownership boundary: CLONE_THREAD.
// Share one allocation, but keep independent locks (in particular, a
// thread-group operation may need the parent or signal locks).
pub struct ProcessState {
    pub parent: SpinNoIrqLock<Option<Weak<TaskControlBlock>>>,
    pub children: SpinNoIrqLock<BTreeMap<Pid, Arc<TaskControlBlock>>>,
    pub child_waiters: SpinNoIrqLock<ChildWaiters>,
    pub thread_group: SpinNoIrqLock<ThreadGroup>,
    pub pgid: SpinNoIrqLock<PGid>,
    pub elf: SpinNoIrqLock<Option<Arc<dyn File>>>,
    #[cfg(not(feature = "smp"))]
    forks_since_exec: core::sync::atomic::AtomicU8,
    pub itimers: SpinNoIrqLock<[ITimer; 3]>,
}

impl ProcessState {
    fn new(parent: Option<Weak<TaskControlBlock>>, pgid: PGid, elf: Option<Arc<dyn File>>) -> Self {
        Self {
            parent: SpinNoIrqLock::new(parent),
            children: SpinNoIrqLock::new(BTreeMap::new()),
            child_waiters: SpinNoIrqLock::new(ChildWaiters::default()),
            thread_group: SpinNoIrqLock::new(ThreadGroup::new()),
            pgid: SpinNoIrqLock::new(pgid),
            elf: SpinNoIrqLock::new(elf),
            #[cfg(not(feature = "smp"))]
            forks_since_exec: core::sync::atomic::AtomicU8::new(0),
            itimers: SpinNoIrqLock::new([ITimer::ZERO; 3]),
        }
    }
}

// waitpid usually has one waiter. Keep the lowest TID inline so that
// notifications still visit all waiters in ascending order.
#[derive(Default)]
pub struct ChildWaiters {
    first: Option<(Tid, Waker)>,
    others: BTreeMap<Tid, Waker>,
}

impl ChildWaiters {
    pub fn insert(&mut self, tid: Tid, waker: &Waker) {
        match &mut self.first {
            None => self.first = Some((tid, waker.clone())),
            Some((id, old)) if *id == tid => old.clone_from(waker),
            Some((id, old)) if tid < *id => {
                self.others.insert(*id, core::mem::replace(old, waker.clone()));
                *id = tid;
            }
            Some(_) => { self.others.insert(tid, waker.clone()); }
        }
    }

    pub fn remove(&mut self, tid: &Tid) {
        if self.first.as_ref().is_some_and(|(id, _)| id == tid) {
            self.first = self.others.pop_first();
        } else {
            self.others.remove(tid);
        }
    }

    // Release the registration lock before invoking any callback. With
    // a single parent waiter, leave the empty tree in its original slot.
    pub(super) fn wake_all(waiters: &SpinNoIrqLock<Self>) {
        let mut list = waiters.lock();
        if list.others.is_empty() {
            let first = list.first.take();
            drop(list);
            if let Some((_, waker)) = first { waker.wake(); }
        } else {
            let all = core::mem::take(&mut *list);
            drop(list);
            all.wake_many();
        }
    }

    #[inline(never)]
    fn wake_many(self) {
        if let Some((_, first)) = self.first { first.wake(); }
        for waker in self.others.into_values() { waker.wake(); }
    }
}

impl Deref for TaskControlBlock {
    type Target = ProcessState;
    #[inline]
    fn deref(&self) -> &Self::Target { &self.process }
}

/// Task
pub struct TaskControlBlock {
    // ! immutable
    /// task id
    pub tid: TidHandle,
    /// leader of the thread group
    pub leader: Option<Weak<TaskControlBlock>>,
    /// Immutable for the lifetime of the thread group. Reaping retains
    /// the leader's TID until the final member has exited.
    tgid: Pid,
    // ! mutable only in self context , only accessed by current task
    // Only uninitialized inside prepare_fork, before the Arc is published.
    trap_context: UPSafeCell<core::mem::MaybeUninit<TrapContext>>,
    pub vfork_waker: UPSafeCell<Option<Waker>>,
    /// waker for waiting on events
    waker: UPSafeCell<Option<Waker>>,
    // Only the outer poller and its suspended UP run_slice may own this
    // continuation. Signal delivery and wakeups never access it.
    #[cfg(not(feature = "smp"))]
    pub(super) slice: UPSafeCell<schedule::SliceState>,
    /// address of task's thread ID
    pub tid_address: UPSafeCell<TidAddress>,
    /// time recorder for a task
    pub time_recorder: UPSafeCell<TimeRecorder>,
    /// Futexes used by the task.
    pub robust: UPSafeCell<UserPtrRaw<RobustListHead>>,
    // ! mutable only in self context, can be accessed by other tasks
    /// exit code of the task
    pub exit_code: AtomicUsize,
    /// Unconsumed job-control event. A stop stores the signal, continue stores 0xffff.
    pub wait_job_event: AtomicUsize,
    process: Arc<ProcessState>,
    #[allow(unused)]
    /// base address of the user stack, can be used in thread create
    pub base_size: AtomicUsize,
    /// status of the task
    pub(super) task_status: AtomicUsize,
    /// Set under the signal lock on enqueue or deferred mask restoration.
    pub(crate) signal_work: AtomicBool,
    // ! mutable in self and other tasks
    /// virtual memory space of the task
    pub vm_space: UPSafeCell<Arc<crate::sync::mutex::SpinLock<UserVmSpace>>>,
    /// Lock-free cached page table root token and ASID for fast context switches
    pub pt_token: AtomicUsize,
    pub pt_asid: AtomicUsize,
    /// file descriptor table
    pub fd_table: Arc<crate::sync::mutex::SpinLock<FdTable>>,
    // Private to a TID. Even when the disposition table is shared,
    // the pending signals and mask belong to this task.
    pub sig_manager: SpinNoIrqLock<SigManager>,
    /// the signal stack
    pub sig_stack: SpinNoIrqLock<Option<SigStack>>,
    pub(crate) fs: Arc<FsContext>,
    /// posix timers
    pub posix_timers: SpinNoIrqLock<BTreeMap<TimerId, PosixTimer>>,
    pub next_timer_id: AtomicU32,
    #[cfg(feature = "smp")]
    /// sche_entity of the task
    pub sche_entity: Shared<TaskLoadTracker>,
    /// the cpu allowed to run this task
    pub cpu_allowed: AtomicUsize,
    /// the processor id of the task
    pub processor_id: AtomicUsize,
    /// the priority of the task
    pub priority: AtomicI32,
    /// High word is the Linux policy (including RESET_ON_FORK); low word is RT priority.
    scheduling: core::sync::atomic::AtomicU64,
    /// A FIFO thread preempted by a higher priority keeps its place among equals.
    fifo_preempted: AtomicBool,
    pub ruid: AtomicI32,
    pub euid: AtomicI32,
    pub suid: AtomicI32,
    pub rgid: AtomicI32,
    pub egid: AtomicI32,
    pub sgid: AtomicI32
}

// A lone process or a leader with one worker needs no tree allocation.
// Keep both inline slots in TID order: the allocator can recycle a TID
// lower than the leader. Larger groups can reuse an ordered, directly
// indexed set across waves of worker creation. Limit its backing store
// to one page, and keep sparse or high TIDs on the ordered tree.
type Member = (Tid, Weak<TaskControlBlock>);
const MEMBER_LIMIT: usize = PAGE_SIZE / core::mem::size_of::<Option<Member>>();

enum Members {
    Inline([Option<Member>; 2]),
    Indexed(Vec<Option<Member>>, usize),
    Tree(BTreeMap<Tid, Weak<TaskControlBlock>>),
}

impl Members {
    // Grow only when a new high-water TID is seen. No shifting or
    // compaction on exit. Iteration skips holes in ascending TID order.
    #[inline(never)]
    fn grow_and_insert(&mut self, id: Tid, task: Weak<TaskControlBlock>) -> bool {
        let high = match self {
            Self::Inline([Some((_, _)), Some((second, _))]) => id.max(*second),
            Self::Indexed(..) => id,
            _ => unreachable!(),
        };
        if high < MEMBER_LIMIT {
            let end = (high + 1).next_power_of_two().min(MEMBER_LIMIT);
            if let Self::Inline(slots) = self {
                let mut entries = Vec::new();
                if entries.try_reserve_exact(end).is_ok() {
                    entries.resize_with(end, || None);
                    for (key, old) in slots.iter_mut().filter_map(Option::take) {
                        entries[key] = Some((key, old));
                    }
                    entries[id] = Some((id, task));
                    *self = Self::Indexed(entries, 3);
                    return true;
                }
            } else if let Self::Indexed(entries, used) = self {
                if entries.try_reserve_exact(end - entries.len()).is_ok() {
                    entries.resize_with(end, || None);
                    entries[id] = Some((id, task));
                    *used += 1;
                    return true;
                }
            }
        }
        // The direct array is optional. Transfer all existing weak
        // references without upgrading them or changing alive counts.
        let entries = match self {
            Self::Inline(slots) => slots.as_mut_slice(),
            Self::Indexed(entries, _) => entries.as_mut_slice(),
            Self::Tree(_) => unreachable!(),
        };
        let mut tree = BTreeMap::new();
        for (key, old) in entries.iter_mut().filter_map(Option::take) {
            tree.insert(key, old);
        }
        tree.insert(id, task);
        *self = Self::Tree(tree);
        true
    }

    #[inline]
    fn insert(&mut self, id: Tid, task: Weak<TaskControlBlock>) -> bool {
        let slots = match self {
            Self::Inline(slots) => slots,
            Self::Indexed(entries, used) => {
                if let Some(slot) = entries.get_mut(id) {
                    let added = slot.replace((id, task)).is_none();
                    *used += usize::from(added);
                    return added;
                }
                return self.grow_and_insert(id, task);
            }
            Self::Tree(tree) => return tree.insert(id, task).is_none(),
        };
        if slots[0].is_none() {
            slots[0] = Some((id, task));
            return true;
        }
        let first = slots[0].as_ref().unwrap().0;
        if first == id {
            slots[0] = Some((id, task));
            return false;
        }
        if slots[1].is_none() {
            if id < first {
                slots[1] = slots[0].take();
                slots[0] = Some((id, task));
            } else {
                slots[1] = Some((id, task));
            }
            return true;
        }
        if slots[1].as_ref().unwrap().0 == id {
            slots[1] = Some((id, task));
            return false;
        }
        self.grow_and_insert(id, task)
    }

    #[inline]
    fn remove(&mut self, id: Tid) -> bool {
        match self {
            Self::Inline(slots) => {
                if slots[0].as_ref().is_some_and(|(key, _)| *key == id) {
                    slots[0] = slots[1].take();
                } else if slots[1].as_ref().is_some_and(|(key, _)| *key == id) {
                    slots[1] = None;
                } else {
                    return false;
                }
                true
            }
            Self::Indexed(entries, used) => {
                let removed = entries.get_mut(id).and_then(Option::take).is_some();
                *used -= usize::from(removed);
                removed
            }
            Self::Tree(tree) => tree.remove(&id).is_some(),
        }
    }

    #[inline]
    fn iter(&self) -> impl Iterator<Item = (&Tid, &Weak<TaskControlBlock>)> {
        let (pair, tree) = match self {
            Self::Inline(slots) => (slots.as_slice(), None),
            Self::Indexed(entries, _) => (entries.as_slice(), None),
            Self::Tree(tree) => (&[][..], Some(tree)),
        };
        pair.iter().flatten().map(|(id, task)| (id, task))
            .chain(tree.into_iter().flatten())
    }
}

/// Hold a group of threads which belongs to the same process.
pub struct ThreadGroup {
    members: Members,
    alive: usize,
    pub group_exiting: bool,
    pub group_exit_code: usize,
}

impl ThreadGroup {
    /// Create a new thread group.
    pub fn new() -> Self {
        Self {
            members: Members::Inline([None, None]),
            alive: 0,
            group_exiting: false,
            group_exit_code: 0
        }
    }
    /// Match a sole signal recipient without constructing a tree iterator
    /// for the common inline representation. Count zombies just like len().
    #[inline]
    pub(crate) fn only_member(&self, tid: Tid) -> bool {
        match &self.members {
            Members::Inline([Some((id, _)), None]) => *id == tid,
            Members::Inline(_) => false,
            Members::Indexed(entries, used) => *used == 1 && entries.get(tid).is_some_and(Option::is_some),
            Members::Tree(tree) => tree.len() == 1 && tree.contains_key(&tid),
        }
    }

    /// Get the number of threads in the group.
    pub fn len(&self) -> usize {
        match &self.members {
            Members::Inline(slots) => usize::from(slots[0].is_some()) + usize::from(slots[1].is_some()),
            Members::Indexed(_, used) => *used,
            Members::Tree(tree) => tree.len(),
        }
    }
    /// Only retain the weak reference, the manager keeps the task alive.
    pub fn push(&mut self, task: &Arc<TaskControlBlock>) {
        if self.members.insert(task.tid(), Arc::downgrade(task)) && !task.is_zombie() {
            self.alive += 1;
        }
    }
    /// Zombies already left the live count in do_exit.
    pub fn remove(&mut self, task: &TaskControlBlock) {
        if self.members.remove(task.tid()) && !task.is_zombie() {
            self.alive -= 1;
        }
    }
    pub fn add_alive(&mut self, val: usize) {
        if self.alive + val > self.len() {
            panic!("[ThreadGroup::add_alive] alive > len")
        }
        self.alive += val;
    }
    pub fn sub_alive(&mut self, val: usize) {
        if self.alive < val {
            panic!("[ThreadGroup::sub_alive] alive < 0")
        }
        self.alive -= val;
    }
    pub fn get_alive(&self) -> usize {
        self.alive
    }
    /// Get an iterator over the tasks in the group.
    pub fn iter(&self) -> impl Iterator<Item = Arc<TaskControlBlock>> + '_ {
        self.members.iter().filter_map(|(_, t)| t.upgrade())
    }
    /// Get an iterator over the TIDs in the group.
    pub fn iter_tid(&self) -> impl Iterator<Item = &Tid> + '_ {
        self.members.iter().map(|(id, _)| id)
    }

    pub fn clear(&mut self) {
        self.alive = 0;
        self.members = Members::Inline([None, None]);
    }
}

impl Drop for TaskControlBlock {
    fn drop(&mut self) {
        // info!("Dropping TCB {}", self.tid.0);
    }
}

impl TaskControlBlock {
    generate_upsafecell_accessors!(
        //trap_cx_ppn: PhysPageNum,
        vfork_waker: Option<Waker>,
        tid_address: TidAddress,
        time_recorder: TimeRecorder
    );
    generate_with_methods!(
        fd_table: FdTable,
        children: BTreeMap<Pid, Arc<TaskControlBlock>>,
        thread_group: ThreadGroup,
        sig_manager: SigManager,
        vm_space: UserVmSpace,
        itimers: [ITimer;3],
        posix_timers: BTreeMap<TimerId, PosixTimer>
    );
    #[cfg(feature = "smp")]
    generate_with_methods!(
        sche_entity: TaskLoadTracker
    );
    generate_atomic_accessors!(
        exit_code: usize,
        cpu_allowed: usize,
        processor_id: usize,
        euid: i32,
        ruid: i32,
        suid: i32,
        rgid: i32,
        egid: i32,
        sgid: i32,
        next_timer_id: u32
    );
    generate_state_methods!(
        Ready,
        Running,
        Zombie,
        Stopped,
        Interruptable,
        UnInterruptable
    );
    pub fn with_cwd<T>(&self, f: impl FnOnce(&Arc<dyn Dentry>) -> T) -> T {
        f(&self.fs.cwd.lock())
    }

    pub fn with_mut_cwd<T>(&self, f: impl FnOnce(&mut Arc<dyn Dentry>) -> T) -> T {
        f(&mut self.fs.cwd.lock())
    }

    /// get the process id for a process or leader id for a thread
    #[inline]
    pub fn pid(self: &Arc<Self>) -> Pid {
        self.tgid
    }
    /// get task id
    pub fn gettid(&self) -> usize {
        self.tid.0
    }
    /// get process group id
    pub fn pgid(&self) -> PGid {
        *self.pgid.lock()
    }
    /// set process group id
    pub fn set_pgid(&self, pgid: PGid) {
        *self.pgid.lock() = pgid
    }
    /// get task id
    pub fn tid(&self) -> Tid {
        self.tid.0
    }
    /// get trap_cx of the task
    #[inline]
    pub fn get_trap_cx(&self) -> &mut TrapContext {
        // SAFETY: new installs the initial frame and prepare_fork fills the
        // detached allocation before child.assume_init(). No other constructors.
        unsafe { self.trap_context.exclusive_access().assume_init_mut() }
    }
    /// get vm_space token of the task (lock-free)
    #[inline]
    pub fn get_user_token(&self) -> usize {
        self.pt_token.load(Ordering::Relaxed)
    }
    /// get task_status of the task
    #[inline]
    pub fn get_status(&self) -> TaskStatus {
        TaskStatus::from_repr(self.task_status.load(Ordering::Acquire)).unwrap()
    }
    /// switch to the task's page table (lock-free)
    #[inline]
    pub unsafe fn switch_page_table(&self) {
        let token = self.pt_token.load(Ordering::Relaxed);
        let asid = self.pt_asid.load(Ordering::Relaxed);
        hal::pagetable::PageTable::<crate::mm::allocator::FrameAllocator>::enable_low_raw(token, asid);
        if asid == 0 {
            hal::instruction::Instruction::tlb_flush_all();
        }
    }
    /// get memory space
    pub fn get_vm_space(&self) -> &Arc<crate::sync::mutex::SpinLock<UserVmSpace>> {
        &self.vm_space
    }
    /// get parent task
    pub fn parent(&self) -> Option<Weak<Self>> {
        self.parent.lock().clone()
    }
    /// Upgrade under the parent lock without copying the weak handle.
    pub fn parent_task(&self) -> Option<Arc<Self>> {
        self.parent.lock().as_ref().and_then(Weak::upgrade)
    }

    /// get child tasks
    pub fn children(&self) -> impl DerefMut<Target = BTreeMap<Tid, Arc<Self>>> + '_ {
        self.children.lock()
    }
    /// add a child task
    pub fn add_child(&self, child: Arc<TaskControlBlock>) {
        self.children.lock().insert(child.gettid(),child);
    }
    /// remove a child task
    pub fn remove_child(&self, pid: usize) {
        self.children.lock().remove(&pid);
    }
    /// check whether the task is the leader of the thread group   
    pub fn is_leader(&self) -> bool {
        self.leader.is_none()
    }
    /// get the clone of ref of the leader of the thread group
    pub fn get_leader(self: &Arc<Self>) -> Arc<Self> {
        if self.is_leader() {
            self.clone()
        } else{
            self.leader.as_ref().unwrap().upgrade().unwrap()
        }
    }

    ///
    pub fn priority(&self) -> AtomicI32 {
        AtomicI32::new(self.priority.load(Ordering::SeqCst))
    }

    /// 
    pub fn set_priority(&self, priority: i32) {
        self.priority.store(priority, Ordering::SeqCst);
    }
    pub fn sched_policy(&self) -> i32 {
        (self.scheduling.load(Ordering::Acquire) >> 32) as i32
    }

    pub fn rt_priority(&self) -> i32 {
        self.scheduling.load(Ordering::Acquire) as i32
    }

    pub fn is_rt(&self) -> bool {
        self.rt_priority() > 0
    }

    pub fn is_fifo(&self) -> bool {
        self.sched_policy() & !SCHED_RESET_ON_FORK == SCHED_FIFO
    }

    pub fn mark_fifo_preemption(&self) {
        self.fifo_preempted.store(true, Ordering::Release);
    }

    pub fn take_fifo_preemption(&self) -> bool {
        // Ordinary wakeups have no pending FIFO handoff. Avoid a write
        // to the task's cache line on every enqueue in that case.
        self.fifo_preempted.load(Ordering::Acquire)
            && self.fifo_preempted.swap(false, Ordering::AcqRel)
    }

    pub fn set_scheduling(&self, policy: Option<i32>, priority: i32) -> Result<(), SysError> {
        let previous = self.scheduling.fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
            let policy = policy.unwrap_or((old >> 32) as i32);
            let valid = match policy & !SCHED_RESET_ON_FORK {
                SCHED_OTHER => priority == 0,
                SCHED_FIFO | SCHED_RR => (1..=99).contains(&priority),
                _ => false,
            };
            valid.then_some(((policy as u64) << 32) | priority as u32 as u64)
        }).map_err(|_| SysError::EINVAL)?;
        if previous as i32 != priority {
            crate::executor::reprioritize(self);
        }
        Ok(())
    }

    fn inherited_scheduling(&self) -> u64 {
        let scheduling = self.scheduling.load(Ordering::Acquire);
        if (scheduling >> 32) as i32 & SCHED_RESET_ON_FORK != 0 { 0 } else { scheduling }
    }

    ///
    pub fn alloc_timer_id(&self) -> TimerId {
        self.next_timer_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl TaskControlBlock {
    /// new a task with elf data
    pub fn new<T: Reader + ?Sized>(elf: &xmas_elf::ElfFile<'_, T>, elf_file: Option<Arc<dyn File>>, path: &str) -> Result<Arc<Self>, SysError> {
        // note: the kernel stack must be allocated before the user page table is created
        // alloc a pid and a kernel stack in kernel space
        let tid_handle = tid_alloc();
        let pgid = tid_handle.0;
        // memory_set with elf program headers/trampoline/trap context/user stack
        let (
            mut vm_space,
            stack_top,
            entry_point,
            auxv
        ) = UserVmSpace::from_elf(&elf, elf_file.clone())?;
        vm_space.enable();
        let (user_sp, argc, argv, envp) = user_stack_init(
            &mut vm_space, stack_top, vec![String::from(path)], Vec::new(), auxv,
        );

        // initproc should set current working dir to root dentry
        let root_dentry = {
            let dcache = DCACHE.lock();
            Arc::clone(dcache.get("/").unwrap())
        };

        let pt_token = vm_space.get_page_table().get_token();
        let pt_asid = vm_space.asid();
        let task_control_block = Arc::new(Self {
            tid: tid_handle,
            leader: None,
            tgid: pgid,
            trap_context: UPSafeCell::new(core::mem::MaybeUninit::new(
                TrapContext::app_init_context(
                    entry_point,
                    user_sp,
                    argc,
                    argv,
                    envp,
                )
            )),
            waker: UPSafeCell::new(None),
            #[cfg(not(feature = "smp"))]
            slice: UPSafeCell::new(schedule::SliceState::Idle),
            vfork_waker: UPSafeCell::new(None),
            tid_address: UPSafeCell::new(TidAddress::new()),
            time_recorder: UPSafeCell::new(TimeRecorder::new()),
            exit_code: AtomicUsize::new(0),
            wait_job_event: AtomicUsize::new(0),
            base_size: AtomicUsize::new(user_sp),
            task_status: AtomicUsize::new(TaskStatus::Ready as usize),
            signal_work: AtomicBool::new(false),
            vm_space: UPSafeCell::new(Arc::new(crate::sync::mutex::SpinLock::new(vm_space))),
            pt_token: AtomicUsize::new(pt_token),
            pt_asid: AtomicUsize::new(pt_asid),
            process: Arc::new(ProcessState::new(None, pgid, elf_file)),
            fd_table: Arc::new(crate::sync::mutex::SpinLock::new(FdTable::new())),
            sig_manager: SpinNoIrqLock::new(SigManager::new()),
            sig_stack: SpinNoIrqLock::new(None),
            fs: Arc::new(FsContext::new(root_dentry, 0o022)),
            posix_timers: SpinNoIrqLock::new(BTreeMap::new()),
            next_timer_id: AtomicU32::new(0),
            robust: UPSafeCell::new(UserPtrRaw::new(null_mut())),
            #[cfg(feature = "smp")]
            sche_entity: new_shared(TaskLoadTracker::new()),
            cpu_allowed: AtomicUsize::new(CpuMask::CPU_ALL.bits()),
            processor_id: AtomicUsize::new(current_processor().id()),
            priority: AtomicI32::new(20),
            scheduling: core::sync::atomic::AtomicU64::new(0),
            fifo_preempted: AtomicBool::new(false),
            suid: AtomicI32::new(0),
            euid: AtomicI32::new(0),
            ruid: AtomicI32::new(0),
            sgid: AtomicI32::new(0),
            rgid: AtomicI32::new(0),
            egid: AtomicI32::new(0),
        });
        // info!("in new");
        // task_control_block.get_trap_cx().set_arg_nth(0, user_sp); // set a0 to user_sp
        task_control_block.with_mut_thread_group(|thread_group|thread_group.push(&task_control_block));
        Ok(task_control_block)
    }


    /// The UP poll context borrows this waker. Never create a mutable
    /// reference from a futex, timer or vfork registration during poll.
    #[inline(always)]
    pub fn waker(&self) -> &Option<Waker> {
        self.waker.get_ref()
    }

    #[inline(always)]
    pub fn waker_ref(&self) -> &Option<Waker> {
        self.waker()
    }

    pub(crate) fn set_waker(&self, waker: Waker) {
        #[cfg(not(feature = "smp"))]
        assert!(self.waker().is_none(), "task waker installed twice");
        *self.waker.exclusive_access() = Some(waker);
    }
    /// 
    pub fn wake(&self){
        debug_assert!(!(self.is_zombie() || self.is_running()));
        let waker = self.waker_ref();
        waker.as_ref().unwrap().wake_by_ref();
    }

    /// 
    pub fn exec<T: Reader + ?Sized>(self: &Arc<Self>, elf: &xmas_elf::ElfFile<'_, T>, elf_file: Option<Arc<dyn File>>, argv: Vec<String>, envp: Vec<String>) ->
        Result<(), SysError> {
        // This kernel cannot transfer a running sibling's futex and
        // scheduling state, or replace a zombie leader with its caller.
        // Reject before touching clear_child_tid, robust lists or vfork.
        // A live sibling cannot appear once this leader is alone.
        if !self.is_leader() || self.thread_group.lock().get_alive() != 1 {
            return Err(SysError::EAGAIN);
        }
        // memory_set with elf program headers/trampoline/trap context/user stack
        let (
            mut vm_space, 
            mut user_sp, 
            entry_point, 
            auxv
        ) = UserVmSpace::from_elf(&elf, elf_file.clone())?;

        // Only commit after the new ELF and interpreter were accepted.
        self.mm_release();
        *self.elf.lock() = elf_file;
        #[cfg(not(feature = "smp"))]
        self.forks_since_exec.store(0, Ordering::Relaxed);

        // change hart page table
        vm_space.enable();

        // alloc user resource for main thread again since vm_space has changed
        // push argument to user_stack
        let (new_user_sp, argc, argv, envp) = user_stack_init(&mut vm_space, user_sp, argv, envp, auxv);
        user_sp = new_user_sp;

        // substitute memory_set
        // self.with_mut_vm_space(|m| *m = vm_space);
        self.pt_token.store(vm_space.get_page_table().get_token(), Ordering::Relaxed);
        self.pt_asid.store(vm_space.asid(), Ordering::Relaxed);
        *self.vm_space.exclusive_access() = Arc::new(crate::sync::mutex::SpinLock::new(vm_space));
        // close fd on exec
        self.with_mut_fd_table(|fd_table|fd_table.do_close_on_exec());

        // reset the signal manager and alternate signal stack on exec
        self.with_mut_sig_manager(|sig_manager| sig_manager.reset_on_exec());
        *self.sig_stack.lock() = None;

        // initialize trap_cx
        let mut trap_cx = TrapContext::app_init_context(
            entry_point,
            user_sp,
            argc,
            argv,
            envp,
        );
        //trap_cx.set_arg_nth(0, user_sp); // set a0 to user_sp
        log::debug!("entry: {:x}, argc: {:x}, argv: {:x}, envp: {:x}, sp: {:x}", entry_point, trap_cx.arg_nth(0), trap_cx.arg_nth(1), trap_cx.arg_nth(2), trap_cx.sp());
        *self.get_trap_cx() = trap_cx;
        Ok(())
    }
    /// Construct a detached child. A failed copyout drops its last Arc,
    /// including its TID, without leaving a waiter or a thread-group entry.
    pub(crate) fn prepare_fork(self: &Arc<TaskControlBlock>, flag: CloneFlags) -> Arc<TaskControlBlock> {
        // Keep the process-copy branches and their large stack temporaries
        // out of the common pthread path. These are the only flags governing
        // resource sharing here. TID copyouts, TLS and stack setup still run
        // with the original flags before either kind of child is published.
        #[cfg(not(feature = "smp"))]
        if flag.contains(CloneFlags::THREAD | CloneFlags::VM | CloneFlags::FILES | CloneFlags::FS)
            && !flag.contains(CloneFlags::VFORK)
        {
            return self.build_child::<true>(flag);
        }
        self.build_nonshared_child(flag)
    }

    // Keep the address-space copy and executable readahead live ranges
    // out of a shared-resource clone even when the kernel uses fat LTO.
    #[inline(never)]
    fn build_nonshared_child(self: &Arc<Self>, flag: CloneFlags) -> Arc<Self> {
        self.build_child::<false>(flag)
    }

    #[inline]
    fn build_child<const SHARED: bool>(self: &Arc<Self>, flag: CloneFlags) -> Arc<Self> {
        let tid_handle = tid_alloc();
        let status = AtomicUsize::new(self.get_status() as usize);
        let leader;
        let tgid;
        let process;
        let sig_manager = SpinNoIrqLock::new(SigManager::from_another(&self.sig_manager.lock()));
        let child_sig_stack = if SHARED || flag.contains(CloneFlags::VM) {
            None
        } else {
            *self.sig_stack.lock()
        };

        if SHARED || flag.contains(CloneFlags::THREAD) {
            tgid = self.tgid;
            // Every thread shares its leader's parent cell, including
            // reparenting. A worker can copy the existing weak identity.
            leader = Some(match &self.leader {
                Some(leader) => leader.clone(),
                None => Arc::downgrade(self),
            });
            process = self.process.clone();
        } else {
            tgid = tid_handle.0;
            leader = None;
            let pgid = self.pgid();
            let elf = self.elf.lock().clone();
            // Avoid eager disk traffic for exec-only and one-shot programs.
            // Subsequent workers can share the clean, unmapped file pages.
            #[cfg(not(feature = "smp"))]
            if !flag.intersects(CloneFlags::VM | CloneFlags::VFORK) {
                let n = self.forks_since_exec.load(Ordering::Relaxed);
                if n < 6 {
                    self.forks_since_exec.store(n + 1, Ordering::Relaxed);
                    if let (5, Some(image)) = (n, elf.as_ref()) {
                        if let Ok(inode) = image.inode() {
                            if let Some(ext) = inode.downcast_ref::<crate::fs::ext4::Ext4Inode>() {
                                // Only share existing hits before reading more pages.
                                if let Some(cache) = inode.cache() {
                                    self.with_mut_vm_space(|vm| vm.share_cached_text(image, &cache));
                                }
                                ext.readahead_executable();
                            }
                        }
                    }
                }
            }
            process = Arc::new(ProcessState::new(Some(Arc::downgrade(self)), pgid, elf));
        }
        let fs = if SHARED || flag.contains(CloneFlags::FS) {
            self.fs.clone()
        } else {
            let cwd = self.cwd();
            let mask = *self.fs.umask.lock();
            Arc::new(FsContext::new(cwd, mask))
        };
        let (vm_space, pt_token, pt_asid) = if SHARED || flag.contains(CloneFlags::VM) {
            (
                UPSafeCell::new(self.vm_space.clone()),
                self.pt_token.load(Ordering::Relaxed),
                self.pt_asid.load(Ordering::Relaxed),
            )
        } else {
            let new_vm = self.with_mut_vm_space(|vm| UserVmSpace::from_existed(vm));
            let token = new_vm.get_page_table().get_token();
            let asid = new_vm.asid();
            (UPSafeCell::new(Arc::new(crate::sync::mutex::SpinLock::new(new_vm))), token, asid)
        };
        let fd_table = if SHARED || flag.contains(CloneFlags::FILES) {
            //info!("cloning a file descriptor table");
            self.fd_table.clone()
        } else {
            Arc::new(crate::sync::mutex::SpinLock::new(self.fd_table.lock().clone()))
        };
        let vfork_waker;
        if !SHARED && flag.contains(CloneFlags::VFORK) {
            vfork_waker = UPSafeCell::new(self.waker().clone());
        } else {
            vfork_waker = UPSafeCell::new(None);
        }
        // Allocate before taking the register snapshot. This keeps the
        // large trap frame and the inherited task state out of temporaries
        // that otherwise live across an allocator call on every clone.
        let mut child = Arc::<Self>::new_uninit();
        // No Arc or Weak has escaped since new_uninit.
        #[cfg(not(feature = "smp"))]
        let slot = unsafe { Arc::get_mut_unchecked(&mut child) };
        #[cfg(feature = "smp")]
        let slot = Arc::get_mut(&mut child).unwrap();
        let init = slot.write(Self {
            tid: tid_handle,
            leader,
            tgid,
            trap_context: UPSafeCell::new(core::mem::MaybeUninit::uninit()),
            waker: UPSafeCell::new(None),
            #[cfg(not(feature = "smp"))]
            slice: UPSafeCell::new(schedule::SliceState::Idle),
            vfork_waker,
            tid_address: UPSafeCell::new(TidAddress::new()),
            time_recorder: UPSafeCell::new(TimeRecorder::new()),
            exit_code: AtomicUsize::new(0),
            wait_job_event: AtomicUsize::new(0),
            base_size: AtomicUsize::new(0),
            task_status: status,
            signal_work: AtomicBool::new(false),
            vm_space,
            pt_token: AtomicUsize::new(pt_token),
            pt_asid: AtomicUsize::new(pt_asid),
            process,
            fd_table,
            sig_manager,
            sig_stack: SpinNoIrqLock::new(child_sig_stack),
            fs,
            posix_timers: SpinNoIrqLock::new(BTreeMap::new()),
            next_timer_id: AtomicU32::new(0),
            robust: UPSafeCell::new(UserPtrRaw::new(null_mut())),
            #[cfg(feature = "smp")]
            sche_entity: new_shared(TaskLoadTracker::new()),
            cpu_allowed: AtomicUsize::new(self.cpu_allowed()),
            processor_id: AtomicUsize::new(self.processor_id()),
            priority: self.priority(),
            scheduling: core::sync::atomic::AtomicU64::new(self.inherited_scheduling()),
            fifo_preempted: AtomicBool::new(false),
            suid: AtomicI32::new(self.suid()),
            euid: AtomicI32::new(self.euid()),
            ruid: AtomicI32::new(self.ruid()),
            sgid: AtomicI32::new(self.sgid()),
            rgid: AtomicI32::new(self.rgid()),
            egid: AtomicI32::new(self.egid()),
        });
        self.get_trap_cx().fork_context_into(init.trap_context.exclusive_access());
        // SAFETY: the sole allocation was completely initialized above.
        // No weak references or task-table entries exist before publish.
        unsafe { child.assume_init() }
    }

    /// Called exactly once after all fallible clone setup and before spawn.
    pub(crate) fn publish_fork(&self, child: &Arc<TaskControlBlock>) {
        if child.is_leader() {
            self.add_child(child.clone());
        }
        child.thread_group.lock().push(child);
        if child.is_leader() {
            PROCESS_GROUP_MANAGER.inherit_group(child);
        }
        TASK_MANAGER.add_task(child);
    }

    fn futex_wake(&self, addr: usize, shared: bool, vm: &mut UserVmSpace) {
        let key = if shared {
            if let Some(paddr) = 
                translate_uva_checked(
                    vm, 
                    VirtAddr::from(addr), 
                    PageFaultAccessType::WRITE
                ) {
                FutexHashKey::Shared { paddr }
            } else {
                return;
            }
        } else {
            FutexHashKey::Private {
                mm: self.get_raw_vm_ptr(),
                vaddr: addr.into()
            }
        };

        if futex_manager().wake(&key, 1).is_ok() {
            // println!("[handle_zombie] successfully wake: {:?}", key);
        }
    }

    fn handle_futex_death(&self, addr: UserPtrRaw<AtomicU32>, pi: bool, pending_op: bool, vm: &mut vm::UserVmSpace) -> Result<(), ()> {
        
        let ptr = unsafe { addr.to_raw_ptr_unchecked() };
        if ptr.is_null() || !ptr.is_aligned() { return Err(()); }
        let addr = addr.ensure_write(vm).ok_or(())?;
        let futex = addr.to_ref();
        let mut old_val = futex.load(Ordering::Acquire);
        let mut new_val;
        let mut owner;
        loop {
            owner = old_val & FUTEX_TID_MASK;
            if pending_op && !pi && owner == 0 {
                info!("[handle_futex_death] pending_op: {addr:?}");
                self.futex_wake(futex as *const _ as usize, true, vm);
                return Ok(());
            }
            if owner as usize != self.gettid() {
                return Ok(());
            }
            new_val = (old_val & FUTEX_WAITERS) | FUTEX_OWNER_DIED;
            match futex.compare_exchange(old_val, new_val, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => break,
                Err(v) => old_val = v,
            }
        }
        info!("kernel set futex {:?} form {:#x} to {:#x}", addr, old_val, new_val);
        if !pi & (old_val & FUTEX_WAITERS != 0) {
            self.futex_wake(futex as *const _ as usize, true, vm);
        }
        Ok(())
    }

    fn exit_robust_list(&self) -> Result<(), ()> {
        // No registered list is the normal case on musl. Avoid a VM
        // lookup (and a possible fault walk at address zero) on every exit.
        let raw = *self.robust.get_ref();
        if raw.is_null() { return Ok(()); }
        let head_addr = unsafe { raw.to_raw_ptr_unchecked() } as usize;
        if head_addr % core::mem::align_of::<RobustListHead>() != 0 { return Err(()); }
        let decode = |ptr: UserPtrRaw<RobustList>| {
            let addr = unsafe { ptr.to_raw_ptr_unchecked() } as usize;
            (UserPtrRaw::new((addr & !1) as *const RobustList), addr & 1 != 0)
        };
        // Header fields and the sentinel are in the same validated
        // struct. Snapshot them once, with no user references surviving.
        let (mut entry, mut pi, futex_offset, pending, pip) = {
            let mut vm = self.get_vm_space().lock();
            let head = raw.ensure_read(&mut vm).ok_or(())?;
            self.robust.exclusive_access().reset(null_mut());
            let head = head.to_ref();
            let (first, pi) = decode(head.list.next);
            let (pending, pip) = decode(head.list_op_pending);
            (first, pi, head.futex_offset, pending, pip)
        };
        // glibc uses a negative signed offset. Form an integer address
        // before validation, with no in-bounds pointer arithmetic on it.
        let futex_at = |node: UserPtrRaw<RobustList>| {
            let addr = unsafe { node.to_raw_ptr_unchecked() } as usize;
            UserPtrRaw::new(addr.wrapping_add(futex_offset) as *const AtomicU32)
        };
        let mut next_entry: UserPtrRaw<RobustList>;
        let mut next_pi: bool;
        let mut limit: usize = 2048;
        while entry != raw.cast::<RobustList>() {
            let addr = unsafe { entry.to_raw_ptr_unchecked() } as usize;
            if addr == 0 || addr % core::mem::align_of::<RobustList>() != 0 { return Err(()); }
            {
                let mut vm = self.get_vm_space().lock();
                let node = entry.ensure_read(&mut vm).ok_or(())?;
                (next_entry, next_pi) = decode(node.to_ref().next);
                if entry != pending {
                    self.handle_futex_death(futex_at(entry), pi, false, &mut vm)?;
                }
            }
            entry = next_entry;
            pi = next_pi;
            limit -= 1;
            if limit == 0 {
                break;
            }
        }
        if !pending.is_null() {
            let mut vm = self.get_vm_space().lock();
            let _ = pending.ensure_read(&mut vm).ok_or(())?;
            self.handle_futex_death(futex_at(pending), pip, true, &mut vm)?;
        }
        Ok(())
    }

    fn mm_release(&self) {
        match self.tid_address_ref().clear_child_tid {
            Some(addr) if addr != 0 && (addr & 3) == 0 && addr < Constant::USER_ADDR_SPACE.end => {
                let mut vm = self.get_vm_space().lock();
                #[cfg(not(feature = "smp"))]
                let wake = crate::syscall::futex::may_have_waiters();
                // Resolve a shared futex key and perform the clear with
                // one lookup. When nobody can be waiting, use the VM's
                // verified write ranges instead of walking page tables.
                #[cfg(not(feature = "smp"))]
                let resident = if wake {
                    vm.resident_buffer(addr, size_of::<AtomicU32>(), true)
                } else {
                    None
                };
                #[cfg(feature = "smp")]
                let resident: Option<usize> = None;
                if let Some(ram) = resident {
                    // SAFETY: on UP the locked mapping remains stable.
                    // resident_buffer checked access, write and dirty
                    // bits. The kernel alias preserves word alignment.
                    unsafe { &*(ram as *const AtomicU32) }.store(0, Ordering::Release);
                } else if let Some(word) = UserPtrRaw::new(addr as *mut AtomicU32).ensure_write(&mut vm) {
                    word.to_mut().store(0, Ordering::Release);
                }
                // Other CPUs can enqueue while the clear takes place.
                #[cfg(feature = "smp")]
                let wake = crate::syscall::futex::may_have_waiters();
                if wake {
                    // Protected and missing pages require the resolved
                    // translation after any COW fault from ensure_write.
                    let shared = match resident {
                        Some(ram) => Some(hal::addr::PhysAddr(ram - Constant::KERNEL_ADDR_SPACE.start)),
                        None => translate_uva_checked(&mut vm, VirtAddr(addr), PageFaultAccessType::WRITE),
                    };
                    let private = FutexHashKey::Private { mm: self.get_raw_vm_ptr(), vaddr: VirtAddr(addr) };
                    let mut queues = futex_manager();
                    let _ = queues.wake(&private, 1);
                    if let Some(paddr) = shared {
                        let _ = queues.wake(&FutexHashKey::Shared { paddr }, 1);
                    }
                    drop(queues);
                }
                self.tid_address().clear_child_tid = None;
            }
            _ => {}
        }
        let _ = self.exit_robust_list();
        if let Some(waker) = self.vfork_waker().take() {
            waker.wake();
        }
    }

    pub fn do_exit(self: &Arc<Self>, code: usize) {
        self.exit_with_group(code, self.thread_group.lock());
    }

    fn exit_with_group(self: &Arc<Self>, code: usize, mut tg: MutexGuard<'_, ThreadGroup, SpinNoIrq>) {
        if self.is_zombie() {
            return;
        }
        if self.tid() == INITPROC_PID {
            panic!("initproc exited");
        }
        log::debug!("[do_exit] task {} exiting", self.tid());
        self.exit_code.store(code, Ordering::Release);
        tg.sub_alive(1);
        let is_last = tg.get_alive() == 0;
        if is_last && !tg.group_exiting {
            tg.group_exiting = true;
            tg.group_exit_code = code;
        }
        let group_status = tg.group_exit_code;
        drop(tg);
        self.mm_release();
        self.set_zombie();
        
        if is_last {
            self.with_mut_children(|children|{
                if children.is_empty() {
                    return;
                }
                let initproc = &INITPROC;
                for child in children.values() {
                    if child.is_zombie() {
                        initproc.recv_sigs_process_level(
                            SigInfo { si_signo: SIGCHLD, si_code: SigInfo::CLD_EXITED, si_pid: None }
                        );
                    }
                    *child.parent.lock() = Some(Arc::downgrade(initproc));
                }
                initproc.children.lock().append(children);
            });
            log::debug!("do exit: clear fd table");
            self.with_mut_fd_table(|table|table.clear());
            self.notify_parent_exit(group_status);
        }
    }

    pub fn do_group_exit(self: &Arc<Self>, mut code: usize) {
        let mut tg = self.thread_group.lock();
        if tg.group_exiting {
            code = tg.group_exit_code;
        } else {
            tg.group_exiting = true;
            tg.group_exit_code = code;
            if !tg.only_member(self.tid()) {
                for task in tg.iter() {
                    if task.tid() == self.tid() || task.is_zombie() {
                        continue;
                    }
                    task.recv_sigs(SigInfo { si_signo: SIGKILL, si_code: SigInfo::KERNEL, si_pid: Some(self.pid()) });
                }
            }
        }
        // The group exit decision and the caller's membership accounting
        // use the same guard. Drop it before robust-list or futex work.
        self.exit_with_group(code, tg)
    }

    /// 
    #[deprecated = "use do_exit and do_group_exit instead"]
    pub fn handle_zombie(self: &Arc<Self>) {
        log::info!("[handle_zombie] task {} start to handle itself", self.tid());
        self.mm_release();
    
        let mut thread_group = self.thread_group.lock();

        if !self.get_leader().is_zombie() || (self.is_leader() && thread_group.len() > 1) || (!self.is_leader() && thread_group.len() > 2)
        {
            log::debug!("[handle_zombie] task {} return, {} remain in thread group", self.tid(), thread_group.len());
            if !self.is_leader() {
                // for thread, just remove itself from thread_group and task_manager
                thread_group.remove(self);
                TASK_MANAGER.remove_task(self.tid());
            } else {
                // in receive_signal_at_process_level
                // a zombie leader might cause other threads failed to get signals
                self.with_mut_sig_manager(|s| s.blocked_sigs = SigSet::all());
            }
            return;
        }

        if self.is_leader() {
            assert!(thread_group.len() == 1);
            //info!("therad_group len be {}", thread_group.len());
        } else {
            assert!(thread_group.len() == 2);
            thread_group.remove(self);
            TASK_MANAGER.remove_task(self.tid());
        }

        self.with_mut_children(|children|{
            if children.len() == 0 {
                // info!("task {} has no children, should exit", self.tid.0);
                return;
            }
            let initproc = &INITPROC;
            for child in children.values() {
                if child.is_zombie() {
                    initproc.recv_sigs_process_level(
                        SigInfo { si_signo: SIGCHLD, si_code: SigInfo::CLD_EXITED, si_pid: None }
                    );
                }
                *child.parent.lock() = Some(Arc::downgrade(initproc));
            }
            initproc.children.lock().extend(children.clone()); 
            children.clear();      
        });

        // leader will be removed by parent calling sys_waitpid
        self.with_mut_fd_table(|table|table.clear());
        if self.is_leader() {
            self.set_zombie();
        }else {
            self.get_leader().set_zombie();
        }
        
        drop(thread_group);
        self.notify_parent();
    }

    pub fn get_raw_vm_ptr(&self) -> usize {
        Arc::as_ptr(&self.vm_space) as usize
    }
}


/// caculate the process time of a task
impl TaskControlBlock {
    /// get the sum of time pair of all threads in the process 
    pub fn process_time_pair(&self) ->  (Duration, Duration) {
        self.with_thread_group(|thread_group| -> (Duration, Duration) {
            thread_group.iter()
            .map(|thread| thread.time_recorder().time_pair())
            .reduce(|(user_time_one,kernel_time_one),(user_time_two, kernel_time_two)| {
                (user_time_one + user_time_two, kernel_time_one + kernel_time_two)
            })
            .unwrap()
        })
    }
    /// get the sum of user time of all threads in the process
    pub fn process_user_time(&self) -> Duration {
        self.with_thread_group(|thread_group| -> Duration {
            thread_group.iter()
            .map(|thread| thread.time_recorder().user_time())
            .reduce(|time_one, time_two| time_one + time_two)
            .unwrap()
        })
    }
    /// get the sum of cpu_time of all threads in the process
    pub fn process_cpu_time(&self) -> Duration {
        self.with_thread_group(|thread_group| -> Duration{
            thread_group.iter()
            .map(|thread| thread.time_recorder().processor_time())
            .reduce(|time_one, time_two| time_one + time_two)
            .unwrap()
        })
    }
}



#[derive(Copy, Clone, PartialEq)]
/// 
#[derive(strum::FromRepr)]
#[repr(usize)]
pub enum TaskStatus {
    /// task is ready to run
    Ready,
    /// task is currently running
    Running,
    /// task has [exit], but the TCB hasnt release
    Zombie,
    /// task has stopped, due to stop signal
    Stopped,
    /// task is waiting for an event
    Interruptable,
    /// task is waiting for an event but cannot be interrupt
    UnInterruptable,
}

bitflags! {
    #[repr(C)]
    pub struct CpuMask: usize {
        const CPU0 = 0b0001;
        const CPU1 = 0b0010;
        const CPU2 = 0b0100;
        const CPU3 = 0b1000;
        const CPU_ALL = (1 << hal::board::MAX_PROCESSORS) - 1;
    }
}
