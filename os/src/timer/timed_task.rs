// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use core::{
    clone, future::{poll_fn, Future}, pin::Pin, task::{Context, Poll, Waker}, time::Duration
};
use alloc::sync::Arc;
use log::info;

use crate::{task::task::TaskControlBlock, utils::suspend_now};

use super::{get_current_time_duration, timer::TIMER_MANAGER};
use super::timer::Timer;

/// A future wrapper for a timed task.
pub struct TimedTaskFuture<F: Future + Send + 'static> {
    /// the specific time point when the task expires
    expire: Duration,
    /// the future which use the task
    future: F,
    /// Dropping a completed or cancelled operation disarms its old wakeup.
    waiter: Option<Arc<Waker>>,
}

impl <F: Future + Send + 'static> TimedTaskFuture<F> {
    /// Create a new timed task future.
    pub fn new(deadline: Duration, future: F) -> Self {
        Self {
            expire: get_current_time_duration() + deadline,
            future,
            waiter: None,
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
                    if !this.waiter.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                        let waiter = Arc::new(cx.waker().clone());
                        TIMER_MANAGER.add_timer(Timer::sleep(this.expire, Arc::downgrade(&waiter)));
                        this.waiter = Some(waiter);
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
    let waiter = Arc::new(task.waker().clone().unwrap());
    TIMER_MANAGER.add_timer(Timer::sleep(expire, Arc::downgrade(&waiter)));
    suspend_now().await;
    drop(waiter);
    let now = get_current_time_duration();
    if expire > now {
        expire - now
    }
    else {
        Duration::ZERO
    }
}

/// Wait until a clock sleep expires or an unblocked, non-ignored signal arrives.
pub async fn suspend_clock_sleep(task: &Arc<TaskControlBlock>, expire: Duration) -> Duration {
    let now = get_current_time_duration();
    if expire <= now {
        return Duration::ZERO;
    }
    // For very short residual waits, programming and cancelling a hardware
    // timer can take longer than the wait. Keep IRQs enabled and stop on
    // pending work, including signals that arrived before sleep was armed.
    if expire - now <= Duration::from_micros(40) && task.is_rt() {
        while !crate::executor::has_runnable_task()
            && !task.signal_work.load(core::sync::atomic::Ordering::Acquire)
            && !TIMER_MANAGER.due_by(expire)
        {
            if get_current_time_duration() >= expire {
                return Duration::ZERO;
            }
            core::hint::spin_loop();
        }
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
            let waker = Arc::new(cx.waker().clone());
            TIMER_MANAGER.add_timer(Timer::sleep(expire, Arc::downgrade(&waker)));
            waiter = Some(waker);
        }
        Poll::Pending
    }).await;
    drop(waiter);
    task.with_mut_sig_manager(|manager| {
        manager.wake_sigs = !manager.blocked_sigs;
    });
    task.set_running();
    remaining
}
