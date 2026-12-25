use alloc::{collections::VecDeque, sync::Arc};
use async_task::{Runnable, ScheduleInfo, Task, WithInfo};
use core::{future::Future, sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering}};

use crate::signal::{SigInfo, SIGKILL};
use crate::sync::mutex::SpinNoIrqLock;
use crate::task::{manager::TASK_MANAGER, schedule::UserTaskFuture, task::TaskControlBlock, INITPROC_PID};

struct ReadyTask {
    runnable: Runnable,
    tid: Option<usize>,
    priority: i32,
}

struct ReadyQueues {
    realtime: VecDeque<ReadyTask>,
    normal: VecDeque<ReadyTask>,
    wakeup: Option<ReadyTask>,
    prefer_wakeup: bool,
}

impl ReadyQueues {
    fn insert(&mut self, task: ReadyTask, prefer_front: bool, waking: bool) {
        if task.priority > 0 {
            // Descending priority, FIFO among peers.
            let index = self.realtime.iter().position(|peer| {
                peer.priority < task.priority || (prefer_front && peer.priority == task.priority)
            })
                .unwrap_or(self.realtime.len());
            self.realtime.insert(index, task);
        } else if waking {
            // One recently woken normal thread can hand off to its peer promptly.
            // fetch_normal alternates with the FIFO so repeated wakeups cannot monopolize it.
            if let Some(previous) = self.wakeup.replace(task) {
                self.normal.push_back(previous);
            }
        } else {
            self.normal.push_back(task);
        }
    }

    fn fetch_normal(&mut self) -> Option<ReadyTask> {
        if self.prefer_wakeup || self.normal.is_empty() {
            if let Some(task) = self.wakeup.take() {
                self.prefer_wakeup = false;
                return Some(task);
            }
        }
        self.prefer_wakeup = true;
        self.normal.pop_front()
    }

    fn remove_thread(&mut self, tid: usize) -> Option<ReadyTask> {
        if self.wakeup.as_ref().is_some_and(|entry| entry.tid == Some(tid)) {
            return self.wakeup.take();
        }
        for queue in [&mut self.realtime, &mut self.normal] {
            if let Some(i) = queue.iter().position(|entry| entry.tid == Some(tid)) {
                return queue.remove(i);
            }
        }
        None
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
        ready.insert(ReadyTask { runnable, tid: task.map(|task| task.tid()), priority }, front, waking);
        self.ready_hint.store(true, Ordering::Release);
        if priority > 0 {
            self.update_highest(&ready);
        }
    }

    fn fetch(&self) -> Option<Runnable> {
        // Avoid masking IRQs on every pass around an idle CPU. Both normal
        // and realtime producers publish while holding the queue lock.
        if !self.ready_hint.load(Ordering::Acquire) {
            return None;
        }
        let mut ready = self.ready.lock();
        let next = if let Some(task) = ready.realtime.pop_front() {
            self.update_highest(&ready);
            Some(task)
        } else {
            ready.fetch_normal()
        };
        if ready.realtime.is_empty() && ready.wakeup.is_none() && ready.normal.is_empty() {
            self.ready_hint.store(false, Ordering::Release);
        }
        next.map(|task| task.runnable)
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

#[inline]
pub fn higher_priority_ready(task: &TaskControlBlock) -> bool {
    let highest = local_queue().highest_rt.load(Ordering::Acquire);
    highest > 0 && highest > task.rt_priority()
}

// A target may already be queued when another thread changes its policy.
// Read its latest priority under the same lock used by enqueue.
pub fn reprioritize(task: &TaskControlBlock) {
    for queue in &RUN_QUEUES {
        let mut ready = queue.ready.lock();
        if let Some(mut entry) = ready.remove_thread(task.tid()) {
            entry.priority = task.rt_priority();
            ready.insert(entry, false, false);
            queue.update_highest(&ready);
        }
    }
}

pub fn spawn<F>(future: UserTaskFuture<F>) -> (Runnable, Task<F::Output>)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let tid = future.task.tid();
    let task_for_sched = Arc::downgrade(&future.task);
    // Share the policy word, never a strong task reference. After the
    // first realtime workload normal wakeups still skip Weak::upgrade.
    #[cfg(not(feature = "smp"))]
    let scheduling = future.task.scheduling.clone();
    #[cfg(feature = "smp")]
    let last_cpu = AtomicUsize::new(usize::MAX);
    let schedule = move |runnable: Runnable, info: ScheduleInfo| {
        #[cfg(not(feature = "smp"))]
        if scheduling.load(Ordering::Acquire) as i32 == 0 {
            let queue = local_queue();
            let mut ready = queue.ready.lock();
            ready.insert(ReadyTask { runnable, tid: Some(tid), priority: 0 }, false, !info.woken_while_running);
            queue.ready_hint.store(true, Ordering::Release);
            return;
        }
        let task = task_for_sched.upgrade();
        #[cfg(feature = "smp")]
        let queue = {
            let allowed = task.as_ref().map_or(usize::MAX, |t| t.cpu_allowed());
            let previous = last_cpu.load(Ordering::Relaxed);
            let cpu = if previous < RUN_QUEUES.len() && allowed & (1 << previous) != 0 {
                previous
            } else {
                let cpu = crate::processor::schedule::select_run_queue_index(allowed);
                last_cpu.store(cpu, Ordering::Relaxed);
                cpu
            };
            &RUN_QUEUES[cpu]
        };
        #[cfg(not(feature = "smp"))]
        let queue = local_queue();
        queue.enqueue(runnable, task.as_deref(), !info.woken_while_running);
    };
    async_task::spawn(future, WithInfo(schedule))
}

pub fn kernel_spawn<F>(future: F) -> (Runnable, Task<F::Output>)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let schedule = |runnable| local_queue().enqueue(runnable, None, false);
    async_task::spawn(future, schedule)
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
            core::hint::spin_loop();
        }
    }
}
