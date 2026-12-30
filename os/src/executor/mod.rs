// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Design comparison: NoAxiom 77c4a15 (executor and scheduler roles).
use alloc::{collections::VecDeque, sync::{Arc, Weak}};
use async_task::{Builder, ScheduleInfo, WithInfo};
use core::{future::Future, sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering}};

use crate::signal::{SigInfo, SIGKILL};
use crate::sync::mutex::SpinNoIrqLock;
use crate::task::{manager::TASK_MANAGER, schedule::UserTaskFuture, task::TaskControlBlock, INITPROC_PID};

// Keep identity with the runnable instead of copying it through every
// enqueue/dequeue. A weak task link avoids a cycle through the TCB waker.
// Kernel tasks use None, so they never match a user reprioritization.
pub(crate) struct UserSchedule {
    tid: usize,
    task: Weak<TaskControlBlock>,
    #[cfg(feature = "smp")]
    last_cpu: AtomicUsize,
}

type AsyncRunnable = async_task::Runnable<Option<UserSchedule>>;
#[cfg(feature = "smp")]
type Runnable = AsyncRunnable;

#[cfg(not(feature = "smp"))]
mod local_user;
#[cfg(not(feature = "smp"))]
use local_user::Runnable;
#[cfg(not(feature = "smp"))]
pub(crate) use local_user::spawn_detached;
type Task<T> = async_task::Task<T, Option<UserSchedule>>;

struct ReadyTask {
    runnable: Runnable,
    priority: i32,
}

struct ReadyQueues {
    realtime: VecDeque<ReadyTask>,
    normal: VecDeque<Runnable>,
    wakeup: Option<Runnable>,
    prefer_wakeup: bool,
}

impl ReadyQueues {
    fn insert(&mut self, runnable: Runnable, priority: i32, prefer_front: bool, waking: bool) {
        if priority > 0 {
            let task = ReadyTask { runnable, priority };
            // Descending priority, FIFO among peers.
            let index = self.realtime.iter().position(|peer| {
                peer.priority < task.priority || (prefer_front && peer.priority == task.priority)
            })
                .unwrap_or(self.realtime.len());
            self.realtime.insert(index, task);
        } else {
            self.insert_normal(runnable, waking);
        }
    }

    #[inline(always)]
    fn insert_normal(&mut self, runnable: Runnable, waking: bool) {
        if waking {
            // One recently woken normal thread can hand off to its peer promptly.
            // fetch_normal alternates with the FIFO so repeated wakeups cannot monopolize it.
            if let Some(previous) = self.wakeup.replace(runnable) {
                self.normal.push_back(previous);
            }
        } else {
            self.normal.push_back(runnable);
        }
    }

    fn fetch_normal(&mut self) -> Option<Runnable> {
        if self.prefer_wakeup || self.normal.is_empty() {
            if let Some(task) = self.wakeup.take() {
                self.prefer_wakeup = false;
                return Some(task);
            }
        }
        self.prefer_wakeup = true;
        self.normal.pop_front()
    }

    fn remove_thread(&mut self, tid: usize) -> Option<Runnable> {
        #[cfg(not(feature = "smp"))]
        let matches = |r: &Runnable| matches!(r, Runnable::User(user) if user.tid == tid);
        #[cfg(feature = "smp")]
        let matches = |r: &Runnable| r.metadata().as_ref().is_some_and(|m| m.tid == tid);
        if self.wakeup.as_ref().is_some_and(matches) {
            return self.wakeup.take();
        }
        if let Some(i) = self.realtime.iter().position(|entry| matches(&entry.runnable)) {
            return self.realtime.remove(i).map(|entry| entry.runnable);
        }
        let i = self.normal.iter().position(matches)?;
        self.normal.remove(i)
    }
}

struct RunQueue {
    ready: SpinNoIrqLock<ReadyQueues>,
    highest_rt: AtomicI32,
    ready_hint: AtomicBool,
    deferred_tick: AtomicBool,
}

impl RunQueue {
    const fn new() -> Self {
        Self {
            ready: SpinNoIrqLock::new(ReadyQueues {
                normal: VecDeque::new(),
                wakeup: None,
                prefer_wakeup: true,
                realtime: VecDeque::new(),
            }),
            highest_rt: AtomicI32::new(0),
            ready_hint: AtomicBool::new(false),
            deferred_tick: AtomicBool::new(false),
        }
    }

    fn update_highest(&self, ready: &ReadyQueues) {
        self.highest_rt.store(ready.realtime.front().map_or(0, |task| task.priority), Ordering::Release);
    }

    fn enqueue(&self, runnable: Runnable, task: Option<&TaskControlBlock>, waking: bool) {
        let mut ready = self.ready.lock();
        let priority = task.map_or(0, |task| task.rt_priority());
        let front = task.is_some_and(|task| task.take_fifo_preemption());
        ready.insert(runnable, priority, front, waking);
        self.ready_hint.store(true, Ordering::Release);
        if priority > 0 {
            self.update_highest(&ready);
        }
    }

    #[inline(always)]
    fn fetch(&self) -> Option<Runnable> {
        // Avoid masking IRQs on every pass around an idle CPU. Both normal
        // and realtime producers publish while holding the queue lock.
        if !self.ready_hint.load(Ordering::Acquire) {
            return None;
        }
        self.fetch_locked(&mut self.ready.lock())
    }

    #[inline(always)]
    fn fetch_locked(&self, ready: &mut ReadyQueues) -> Option<Runnable> {
        // Single peer handoff. Recheck both queues under the lock: a timer
        // may have enqueued a realtime task or another normal runnable.
        if ready.realtime.is_empty() && ready.normal.is_empty() {
            let next = ready.wakeup.take();
            ready.prefer_wakeup = next.is_none();
            self.ready_hint.store(false, Ordering::Release);
            return next;
        }
        self.fetch_queued(ready)
    }

    // Keep RT and FIFO dequeue logic (including VecDeque index arithmetic)
    // out of the single-peer handoff in the executor loop.
    #[inline(never)]
    fn fetch_queued(&self, ready: &mut ReadyQueues) -> Option<Runnable> {
        let next = if let Some(task) = ready.realtime.pop_front() {
            self.update_highest(ready);
            Some(task.runnable)
        } else {
            ready.fetch_normal()
        };
        if ready.realtime.is_empty() && ready.wakeup.is_none() && ready.normal.is_empty() {
            self.ready_hint.store(false, Ordering::Release);
        }
        next
    }
}

static RUN_QUEUES: [RunQueue; hal::board::MAX_PROCESSORS] =
    [const { RunQueue::new() }; hal::board::MAX_PROCESSORS];

fn local_queue() -> &'static RunQueue {
    #[cfg(feature = "smp")]
    let cpu = crate::processor::processor::current_processor_id();
    #[cfg(not(feature = "smp"))]
    let cpu = 0;
    &RUN_QUEUES[cpu]
}

pub fn begin_user_poll() {
    local_queue().deferred_tick.store(false, Ordering::Relaxed);
}

pub fn defer_kernel_tick() {
    local_queue().deferred_tick.store(true, Ordering::Relaxed);
}

pub fn has_runnable_task() -> bool {
    local_queue().ready_hint.load(Ordering::Acquire)
}

#[inline]
pub fn time_slice_elapsed(task: &TaskControlBlock) -> bool {
    local_queue().deferred_tick.load(Ordering::Relaxed) && has_runnable_task() && !task.is_fifo()
}

// Every queued RT task and every runnable peer is published via
// ready_hint. With no peer, neither RT nor timeslice preemption applies.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn needs_preemption(task: &TaskControlBlock) -> bool {
    let queue = local_queue();
    if !queue.ready_hint.load(Ordering::Acquire) { return false; }
    higher_priority_ready(task)
        || (queue.deferred_tick.load(Ordering::Relaxed) && !task.is_fifo())
}

#[inline]
pub fn higher_priority_ready(task: &TaskControlBlock) -> bool {
    let highest = local_queue().highest_rt.load(Ordering::Acquire);
    highest > 0 && highest > task.rt_priority()
}

// A user future owns its TCB until completion. Its scheduling callback
// cannot own that same TCB (the TCB holds a waker). On UP the common
// normal-policy case needs just one bit of information. Refresh on every
// spawn (including recycled IDs) and each priority change. Never use this
// hint as a task reference or to derive a real-time priority.
#[cfg(not(feature = "smp"))]
static NEED_RT_LOOKUP: [AtomicBool; crate::task::manager::DIRECT_TIDS] =
    [const { AtomicBool::new(true) }; crate::task::manager::DIRECT_TIDS];

#[cfg(not(feature = "smp"))]
#[inline]
fn refresh_policy_hint(task: &TaskControlBlock) {
    if let Some(hint) = NEED_RT_LOOKUP.get(task.tid()) {
        hint.store(task.is_rt(), Ordering::Release);
    }
}

// A target may already be queued when another thread changes its policy.
// Read its latest priority under the same lock used by enqueue.
pub fn reprioritize(task: &TaskControlBlock) {
    #[cfg(not(feature = "smp"))]
    refresh_policy_hint(task);
    for queue in &RUN_QUEUES {
        let mut ready = queue.ready.lock();
        if let Some(runnable) = ready.remove_thread(task.tid()) {
            ready.insert(runnable, task.rt_priority(), false, false);
            queue.update_highest(&ready);
        }
    }
}

#[cfg(feature = "smp")]
fn schedule_user(runnable: Runnable, info: ScheduleInfo) {
    let meta = runnable.metadata().as_ref().expect("user task metadata");
    let task = meta.task.upgrade();
    #[cfg(feature = "smp")]
    let queue = {
        let allowed = task.as_ref().map_or(usize::MAX, |t| t.cpu_allowed());
        let previous = meta.last_cpu.load(Ordering::Relaxed);
        let cpu = if previous < RUN_QUEUES.len() && allowed & (1 << previous) != 0 {
            previous
        } else {
            let cpu = crate::processor::schedule::select_run_queue_index(allowed);
            meta.last_cpu.store(cpu, Ordering::Relaxed);
            cpu
        };
        &RUN_QUEUES[cpu]
    };
    queue.enqueue(runnable, task.as_deref(), !info.woken_while_running);
}

#[cfg(feature = "smp")]
pub fn spawn<F>(future: UserTaskFuture<F>) -> (Runnable, Task<F::Output>)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let meta = UserSchedule {
        tid: future.task.tid(),
        task: Arc::downgrade(&future.task),
        #[cfg(feature = "smp")]
        last_cpu: AtomicUsize::new(usize::MAX),
    };
    Builder::new().metadata(Some(meta)).spawn(move |_| future, WithInfo(schedule_user))
}

pub fn kernel_spawn<F>(future: F) -> (AsyncRunnable, Task<F::Output>)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let schedule = |runnable: AsyncRunnable| {
        #[cfg(not(feature = "smp"))]
        let runnable = Runnable::Kernel(runnable);
        local_queue().enqueue(runnable, None, false)
    };
    Builder::new().metadata(None::<UserSchedule>).spawn(move |_| future, schedule)
}

#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemStatus {
    Running = 0, 
    ShutingDown = 1,
    #[allow(unused)]
    Rebooting = 2,
}

impl From<usize> for SystemStatus {
    fn from(value: usize) -> Self {
        match value {
            0 => Self::Running,
            1 => Self::ShutingDown, 
            // 2 => Self::Rebooting,
            _ => panic!("system is in unexpected status")
        }
    }
}

static SYSTEM_STATUS: AtomicUsize = AtomicUsize::new(SystemStatus::Running as usize);

pub fn os_send_shutdown() {
    SYSTEM_STATUS.store(SystemStatus::ShutingDown as usize, Ordering::Release);
}

pub fn os_is_shutting_down() -> bool {
    SystemStatus::ShutingDown == SYSTEM_STATUS.load(Ordering::Acquire).into()
}

#[allow(unused)]
pub fn do_shutdown() -> Result<(), ()> {
    if TASK_MANAGER.has_task_except_initproc() {
        TASK_MANAGER.for_each_task(|task| {
            if task.tid() == INITPROC_PID || !task.is_leader() {
                return;
            }
            task.recv_sigs(SigInfo { si_signo: SIGKILL, si_code: SigInfo::KERNEL, si_pid: None });
        });
        Err(())
    } else {
        Ok(())
    }
}

#[cfg(not(feature = "smp"))]
pub fn run_until_idle() -> usize {
    let mut len = 0;
    let mut next = local_queue().fetch();
    while let Some(runnable) = next {
        len += 1;
        next = runnable.run_next();
    }
    len
}

#[cfg(feature = "smp")]
pub fn run_until_idle() -> usize {
    let mut len = 0;
    while let Some(runnable) = local_queue().fetch() {
        runnable.run();
        len += 1;
        if os_is_shutting_down() {
            break;
        }
    }
    len
}

static IDLE_US: [core::sync::atomic::AtomicU64; hal::board::MAX_PROCESSORS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; hal::board::MAX_PROCESSORS];

pub fn idle_centiseconds() -> u64 {
    IDLE_US.iter().map(|time| time.load(Ordering::Relaxed)).sum::<u64>() / 10_000
}

pub fn run_until_shutdown() {
    use hal::instruction::{Instruction, InstructionHal};
    let mut idle_since = None;
    loop {
        let now = crate::timer::get_current_time_us() as u64;
        let tasks = run_until_idle();
        if tasks == 0 {
            let start = idle_since.get_or_insert(now);
            if now - *start >= 10_000 {
                IDLE_US[Instruction::get_tp()].fetch_add(now - *start, Ordering::Relaxed);
                *start = now;
            }
        } else if let Some(start) = idle_since.take() {
            IDLE_US[Instruction::get_tp()].fetch_add(now - start, Ordering::Relaxed);
        }
        if os_is_shutting_down() {
            break;
        }
        if tasks == 0 {
            // Ensure global interrupts are enabled while idle so external IRQs
            // (e.g., UART RX routed to hart 0 on LoongArch64) and timer IRQs can fire.
            unsafe {
                Instruction::enable_interrupt();
            }
            crate::timer::timer::TIMER_MANAGER.check_idle(now);
            #[cfg(not(feature = "smp"))]
            if !has_runnable_task() {
                crate::mm::allocator::scrub_idle_page();
            }
            core::hint::spin_loop();
        }
    }
}
