//! Detached user tasks on one CPU. Only the executor polls the pinned
//! future. Wakers can run in interrupts but never touch the future.
use alloc::{boxed::Box, sync::{Arc, Weak}, task::Wake};
use core::{future::Future, pin::Pin, sync::atomic::{AtomicUsize, Ordering}, task::{Context, Waker}};
use crate::sync::mutex::SpinLock;
use super::{AsyncRunnable, TaskControlBlock, UserTaskFuture, local_queue, refresh_policy_hint, NEED_RT_LOOKUP};

pub(super) enum Runnable {
    User(Arc<User>),
    Kernel(AsyncRunnable),
}

impl Runnable {
    #[inline(always)]
    pub(super) fn run(self) {
        match self {
            Self::User(task) => task.poll(),
            Self::Kernel(task) => { task.run(); }
        }
    }
}

const ASLEEP: usize = 0;
const QUEUED: usize = 1;
const POLLING: usize = 2;
const NOTIFIED: usize = 3;
const DONE: usize = 4;

struct Body {
    future: Pin<Box<dyn Future<Output = ()> + Send>>,
    waker: Waker,
}

pub(super) struct User {
    pub(super) tid: usize,
    task: Weak<TaskControlBlock>,
    state: AtomicUsize,
    // A detached user future installs a waker in the task during its
    // first poll. On exit we must drop the body even if wakers survive.
    body: SpinLock<Option<Body>>,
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
        if waking && ready.wakeup.is_none()
            && NEED_RT_LOOKUP.get(self.tid).is_some_and(|hint| !hint.load(Ordering::Acquire))
        {
            ready.wakeup = Some(Runnable::User(self));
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

    #[inline]
    fn poll(self: Arc<Self>) {
        // A wake before this store is covered by the imminent poll. A
        // later one sets NOTIFIED and is consumed after poll returns.
        self.state.store(POLLING, Ordering::Relaxed);
        // Move only the pinned handle and its stable waker. The queue
        // never accesses this slot. No lock spans a poll or drop.
        let mut body = self.body.lock().take().expect("queued user future");
        if body.future.as_mut().poll(&mut Context::from_waker(&body.waker)).is_ready() {
            self.state.store(DONE, Ordering::Release);
            return;
        }
        *self.body.lock() = Some(body);
        // A concurrent IRQ after successful disarm observes ASLEEP and
        // enqueues directly. A self wake during poll uses FIFO placement.
        if self.state.compare_exchange(POLLING, ASLEEP, Ordering::AcqRel, Ordering::Acquire).is_err() {
            self.enqueue(&mut local_queue().ready.lock(), false);
        }
    }
}

// No join or cancellation handle escapes spawn_user_task. Signals and
// group exit wake the existing future to run its normal cleanup path.
pub(crate) fn spawn_detached<F>(future: UserTaskFuture<F>)
where F: Future<Output = ()> + Send + 'static {
    refresh_policy_hint(&future.task);
    let user = Arc::new(User {
        tid: future.task.tid(),
        task: Arc::downgrade(&future.task),
        state: AtomicUsize::new(ASLEEP),
        body: SpinLock::new(None),
    });
    // Reuse one waker for the lifetime of the user future. poll takes
    // this slot before entering the future and never puts it back on
    // completion, breaking the self reference before the final drop.
    *user.body.lock() = Some(Body {
        future: Box::pin(future),
        waker: Waker::from(user.clone()),
    });
    user.wake();
}
