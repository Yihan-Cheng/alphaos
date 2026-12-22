use core::{
    clone, future::{poll_fn, Future}, pin::Pin, task::{Context, Poll, Waker}, time::Duration
};
use alloc::{boxed::Box, sync::{Arc, Weak}};
use log::info;

use crate::{task::task::TaskControlBlock, utils::suspend_now};

use super::{get_current_time_duration, timer::TIMER_MANAGER};
use super::timer::{Timer, TimerEvent, TimerManager};

/// A future wrapper for a timed task.
pub struct TimedTaskFuture<F: Future + Send + 'static> {
    /// the specific time point when the task expires
    expire: Duration,
    /// the future which use the task
    future: F,
    /// whether the task is in the timer manager
    in_manager: bool,
}

impl <F: Future + Send + 'static> TimedTaskFuture<F> {
    /// Create a new timed task future.
    pub fn new(deadline: Duration, future: F) -> Self {
        Self {
            expire: get_current_time_duration() + deadline,
            future,
            in_manager: false,
        }
    }
}

/// The output of a timed task future.
pub enum TimedTaskOutput <T> {
    /// The task timed out.
    TimedOut,
    /// The task completed successfully.
    OK(T),
}
impl <F: Future + Send + 'static> Future for TimedTaskFuture<F> {
    type Output = TimedTaskOutput<F::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        let this = unsafe { self.get_unchecked_mut() };
        let ret = unsafe { Pin::new_unchecked(&mut this.future).poll(cx) };
        match ret {
            Poll::Pending => {
                if get_current_time_duration() >= this.expire {
                    // log::info!("timed out");
                    Poll::Ready(TimedTaskOutput::TimedOut)
                }
                else {
                    if !this.in_manager {
                        TIMER_MANAGER.add_timer(Timer::new_waker_timer(this.expire, cx.waker().clone()));
                        this.in_manager = true;
                    }
                    Poll::Pending
                }
            }
            Poll::Ready(ret) => Poll::Ready(TimedTaskOutput::OK(ret)),
        }
    }
}

pub struct PendingFuture ;

impl Future for PendingFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context) -> Poll<Self::Output> {
        Poll::Pending
    }
}
/// sleep for seconds
pub async fn ksleep(time: Duration) {
    TimedTaskFuture::new(time,PendingFuture{} ).await;
}
/// suspend out time out task future
pub async fn suspend_timeout(task: &Arc<TaskControlBlock>, time_limit: Duration) -> Duration {
    suspend_until(task, get_current_time_duration() + time_limit).await
}

/// Suspend using a deadline in the timer manager's clock domain.
pub async fn suspend_until(task: &Arc<TaskControlBlock>, expire: Duration) -> Duration {
    if expire <= get_current_time_duration() {
        return Duration::ZERO;
    }
    TIMER_MANAGER.add_timer(Timer::new_waker_timer(expire, task.waker().clone().unwrap()));
    suspend_now().await;
    let now = get_current_time_duration();
    if expire > now {
        expire - now
    }
    else {
        Duration::ZERO
    }
}

/// Keep the registration alive only for the pending operation. An expired
/// timeout must not wake the task in a later, unrelated system call.
pub(crate) fn arm_timeout(expire: Duration, waker: &Waker) -> Arc<Waker> {
    struct SleepWake(Weak<Waker>);

    impl TimerEvent for SleepWake {
        fn callback(self: Box<Self>) -> Option<Timer> {
            if let Some(waker) = self.0.upgrade() {
                waker.wake_by_ref();
            }
            None
        }
    }

    let registration = Arc::new(waker.clone());
    TIMER_MANAGER.add_timer(Timer::new(expire, Box::new(SleepWake(Arc::downgrade(&registration)))));
    registration
}

/// Wait until a clock sleep expires or an unblocked, non-ignored signal arrives.
pub async fn suspend_clock_sleep(task: &Arc<TaskControlBlock>, expire: Duration) -> Duration {
    if expire <= get_current_time_duration() {
        return Duration::ZERO;
    }
    // Publish the wake mask and state together, under the signal queue lock.
    let wake_sigs = task.with_mut_sig_manager(|manager| {
        let wake = !(manager.blocked_sigs | manager.ignored_sets());
        manager.wake_sigs = wake | crate::signal::SigSet::SIGKILL | crate::signal::SigSet::SIGSTOP;
        task.set_interruptable();
        wake
    });

    // Own the waker only while this sleep is active. A cancelled timer must
    // not wake a later syscall once its original deadline eventually arrives.
    let mut waiter = None;
    let remaining = poll_fn(|cx| {
        let remaining = expire.saturating_sub(get_current_time_duration());
        if remaining.is_zero() || task.with_sig_manager(|m| m.check_pending_flag(wake_sigs)) {
            return Poll::Ready(remaining);
        }
        if waiter.is_none() {
            waiter = Some(arm_timeout(expire, cx.waker()));
        }
        Poll::Pending
    }).await;
    drop(waiter);
    task.set_running();
    remaining
}
