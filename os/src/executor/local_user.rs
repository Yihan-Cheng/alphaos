//! Detached user tasks on one CPU. Only the executor polls the pinned
//! future. Wakers can run in interrupts but never touch the future.
use alloc::{sync::{Arc, Weak}, task::Wake};
use core::{sync::atomic::{AtomicUsize, Ordering}, task::Waker};
use crate::sync::UPSafeCell;
use super::{AsyncRunnable, TaskControlBlock, local_queue, refresh_policy_hint, NEED_RT_LOOKUP};

pub(super) enum Runnable {
    User(Arc<User>),
    Kernel(AsyncRunnable),
}

impl Runnable {
    #[inline(always)]
    pub(super) fn run_next(self) -> Option<Self> {
        match self {
            Self::User(task) => task.poll_next(),
            Self::Kernel(task) => {
                task.run();
                if super::os_is_shutting_down() { None } else { local_queue().fetch() }
            }
        }
    }
}

const ASLEEP: usize = 0;
const QUEUED: usize = 1;
const POLLING: usize = 2;
const NOTIFIED: usize = 3;
const DONE: usize = 4;

pub(super) struct User {
    pub(super) tid: usize,
    task: Weak<TaskControlBlock>,
    state: AtomicUsize,
    // The task receives its waker before the initial enqueue.
    // On exit we must drop the body even if wakers survive.
    body: UPSafeCell<Option<crate::task::schedule::LocalUserFuture>>,
}

impl Wake for User {
    #[inline]
    fn wake(self: Arc<Self>) {
        // The queue guard masks interrupts. There are no concurrent CPUs.
        let queue = local_queue();
        let mut ready = queue.ready.lock();
        match self.state.load(Ordering::Relaxed) {
            ASLEEP => self.enqueue(&mut ready, true),
            POLLING => self.state.store(NOTIFIED, Ordering::Relaxed),
            _ => {} // already queued, notified or finished
        }
    }

    #[inline]
    fn wake_by_ref(self: &Arc<Self>) {
        // A running task can yield through wake_by_ref without taking
        // another Arc reference or touching the ready queue. The sole
        // poller cannot resume until this callback (or IRQ) returns.
        match self.state.load(Ordering::Relaxed) {
            ASLEEP => self.clone().wake(),
            POLLING => self.state.store(NOTIFIED, Ordering::Relaxed),
            _ => {}
        }
    }
}

impl User {
    #[inline(always)]
    fn enqueue(self: Arc<Self>, ready: &mut super::ReadyQueues, waking: bool) {
        self.state.store(QUEUED, Ordering::Relaxed);
        // Under the UP queue lock a normal task can use the exact
        // same FIFO/wakeup placement as ReadyQueues::insert. An occupied
        // wakeup slot still moves to the tail. A FIFO preemption token
        // belongs only to an RT task requeued by the poller.
        if NEED_RT_LOOKUP.get(self.tid).is_some_and(|hint| !hint.load(Ordering::Acquire)) {
            ready.insert_normal(Runnable::User(self), waking);
        } else {
            self.enqueue_with_policy(ready, waking);
        }
        local_queue().ready_hint.store(true, Ordering::Release);
    }

    #[inline(never)]
    fn enqueue_with_policy(self: Arc<Self>, ready: &mut super::ReadyQueues, waking: bool) {
        let task = self.task.upgrade().expect("live user future");
        let priority = task.rt_priority();
        ready.insert(Runnable::User(self), priority, task.take_fifo_preemption(), waking);
        if priority > 0 { local_queue().update_highest(ready); }
    }

    // Only the single executor can obtain a runnable and touch the body.
    // QUEUED owns exactly one run token. During POLLING a wake (including
    // from an IRQ) only sets NOTIFIED, never creating a second token.
    #[inline(always)]
    fn poll_next(self: Arc<Self>) -> Option<Runnable> {
        debug_assert_eq!(self.state.load(Ordering::Relaxed), QUEUED);
        self.state.store(POLLING, Ordering::Relaxed);
        let slot = self.body.exclusive_access();
        let body = slot.as_mut().expect("queued user future");
        if body.poll_task().is_ready() {
            self.state.store(DONE, Ordering::Release);
            // Break the self-reference outside the queue critical section.
            // Destructors may wake another task or complete shutdown.
            drop(slot.take());
            drop(self);
            return if super::os_is_shutting_down() { None } else { local_queue().fetch() };
        }

        // Disarm and select the successor in one IRQ-masked operation.
        // No IRQ can slip between the notification test and ASLEEP.
        // An in-poll notification keeps the ordinary FIFO/RT placement.
        let queue = local_queue();
        let mut ready = queue.ready.lock();
        if self.state.load(Ordering::Relaxed) == POLLING {
            self.state.store(ASLEEP, Ordering::Relaxed);
            // Pending retains the TCB and its waker, so this is never
            // the final release and cannot invoke a destructor here.
            drop(self);
        } else if ready.normal.is_empty()
            && (ready.wakeup.is_none() || !ready.prefer_wakeup)
            && ready.realtime.is_empty() && !super::os_is_shutting_down()
            && NEED_RT_LOOKUP.get(self.tid).is_some_and(|hint| !hint.load(Ordering::Acquire))
        {
            // Inserting this task into an empty FIFO and calling
            // fetch_normal would immediately pop its token. A pending
            // wakeup must remain visible and have priority next time.
            // The queue lock excludes interrupt-driven wakes throughout.
            self.state.store(QUEUED, Ordering::Relaxed);
            ready.prefer_wakeup = true;
            queue.ready_hint.store(ready.wakeup.is_some(), Ordering::Release);
            return Some(Runnable::User(self));
        } else {
            self.enqueue(&mut ready, false);
        }
        if super::os_is_shutting_down() { return None; }
        queue.fetch_locked(&mut ready)
    }
}

// No join or cancellation handle escapes spawn_user_task. Signals and
// group exit wake the existing future to run its normal cleanup path.
pub(crate) fn spawn_detached(future: crate::task::schedule::LocalUserFuture) {
    refresh_policy_hint(&future.task);
    let user = Arc::new(User {
        tid: future.task.tid(),
        task: Arc::downgrade(&future.task),
        state: AtomicUsize::new(ASLEEP),
        body: UPSafeCell::new(Some(future)),
    });
    // Install the same waker before enqueue, including for a task that
    // never needs to instantiate its general syscall coroutine.
    let task = &user.body.get_ref().as_ref().unwrap().task;
    task.set_waker(Waker::from(user.clone()));
    user.wake();
}
