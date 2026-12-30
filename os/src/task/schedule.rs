// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use alloc::sync::Arc;
use hal::{constant::{Constant, ConstantsHal}, println, trap::{TrapContext, TrapContextHal}};
use core::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

use log::{debug, info, trace};
use crate::{syscall::SysError, timer::get_current_time_duration};
use crate::task::TaskControlBlock;
use crate::executor;
use crate::utils::async_utils::{get_waker,suspend_now};
use crate::processor::processor::*;
use crate::trap::trap_return;
use super::{manager::TASK_MANAGER, task::TaskStatus};
use crate::processor::{context::EnvContext,processor::current_processor};

/// The outermost future for user task
pub struct UserTaskFuture <F: Future + Send + 'static>{
    /// pub for cpu_mask
    pub task: Arc<TaskControlBlock>,
    env: EnvContext,
    future: F,
}
/// The outermost future for kernel task
pub struct KernelTaskFuture<F: Future<Output = ()> + Send + 'static> {
    env: EnvContext,
    future: F,
}

impl <F: Future + Send + 'static> UserTaskFuture <F> {
    #[inline]
    /// new a user task future
    pub fn new(task: Arc<TaskControlBlock>, future: F) -> Self {
        Self {
            task,
            env: EnvContext::new(),
            future,
        }
    }
}

// A new UP task can run synchronously all the way through exit. Keep
// the task and switch context in its queue node, and pin the general
// syscall coroutine only when the task first needs it.
#[cfg(not(feature = "smp"))]
type Continuation = Pin<alloc::boxed::Box<dyn Future<Output = ()> + Send>>;

#[cfg(not(feature = "smp"))]
pub(crate) struct LocalUserFuture {
    pub(crate) task: Arc<TaskControlBlock>,
    env: EnvContext,
    continuation: Option<Continuation>,
}

#[cfg(not(feature = "smp"))]
impl LocalUserFuture {
    pub(crate) fn new(task: Arc<TaskControlBlock>) -> Self {
        Self { task, env: EnvContext::new(), continuation: None }
    }

    // Keep the large general syscall state out of the synchronous path.
    #[inline(never)]
    fn start_continuation(task: &Arc<TaskControlBlock>) -> Continuation {
        alloc::boxed::Box::pin(run_tasks(task.clone()))
    }

    #[inline(always)]
    fn poll_current(task: &Arc<TaskControlBlock>, continuation: &mut Option<Continuation>,
        cx: &mut Context<'_>) -> Poll<()> {
        let parked = matches!(task.slice.get_ref(),
            SliceState::Pipe(..) | SliceState::Waiting(..) | SliceState::Futex(..));
        // Parked operations are already inside run_slice. They
        // must resume at their original await even if a signal arrived.
        // A new task instead observes all the usual entry checks.
        if parked || (continuation.is_none() && !leave_user_loop(task)
            && !task.signal_work.load(core::sync::atomic::Ordering::Acquire))
        {
            let (a0, pending) = core::task::ready!(poll_slice(task, cx));
            if continuation.is_none() && pending.is_none() && task.is_zombie() {
                // The synchronous exit already released the robust list,
                // child TID and process resources. No pending syscall or
                // suspended coroutine exists to be polled or cancelled.
                finish_task(task);
                return Poll::Ready(());
            }
            *task.slice.exclusive_access() = SliceState::Returned(a0, pending);
        }
        continuation.get_or_insert_with(|| Self::start_continuation(task))
            .as_mut().poll(cx)
    }
    // Only the UP executor drives this object. The pinned continuation
    // and the current-task Arc both remain in place until switch-out.
    #[inline(always)]
    pub(crate) fn poll_task(&mut self) -> Poll<()> {
        executor::begin_user_poll();
        switch_to_current_task(current_processor(), &mut self.task, &mut self.env);
        let waker = self.task.waker_ref().as_ref().expect("scheduled task waker");
        let result = Self::poll_current(&self.task, &mut self.continuation,
            &mut Context::from_waker(waker));
        switch_out_current_task(current_processor(), &mut self.env);
        result
    }
}

#[cfg(feature = "smp")]
impl <F:Future+Send+'static> Future for UserTaskFuture<F> {
    type Output = F::Output;
    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        //info!("now poll task {}", self.task.tid());
        let this = unsafe {self.get_unchecked_mut()};
        executor::begin_user_poll();
        switch_to_current_task(current_processor(),&mut this.task,&mut this.env);
        let ret = unsafe{Pin::new_unchecked(&mut this.future).poll(cx)};
        //info!("switch out current task, current task is {}", current_task().unwrap().tid());
        switch_out_current_task(current_processor(),&mut this.env);
        ret
    }
}

impl<F: Future<Output = ()> + Send + 'static> KernelTaskFuture<F> {
    /// new a kernel task future
    pub fn new(future: F) -> Self {
        Self {
            env: EnvContext::new(),
            future,
        }
    }
}
impl<F: Future<Output = ()> + Send + 'static> Future for KernelTaskFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = unsafe { self.get_unchecked_mut() };
        switch_to_current_kernel(current_processor(),&mut this.env);
        let ret = unsafe { Pin::new_unchecked(&mut this.future).poll(cx) };
        switch_to_current_kernel(current_processor(),&mut this.env);
        ret
    }
}

// A task never owns more than one parked operation. Idle also covers
// every ordinary async wait. Returned is consumed before run_tasks can
// execute another syscall or park for a signal.
#[cfg(not(feature = "smp"))]
pub(super) enum SliceState {
    Idle,
    // Park just the open file and the original coordinates. Large network
    // and buffered operations keep their general stream representation.
    Pipe(usize, Arc<crate::fs::pipefs::PipeFile>, crate::mm::UserSliceRaw<u8>),
    Futex(usize, crate::syscall::futex::FutexHashKey),
    Waiting(usize, crate::syscall::StreamIo),
    Returned(usize, Option<crate::trap::PendingTrap>),
}

#[cfg(not(feature = "smp"))]
fn run_slice(task: &Arc<TaskControlBlock>)
    -> impl Future<Output = (usize, Option<crate::trap::PendingTrap>)> + '_
{
    core::future::poll_fn(move |cx| {
        let slot = task.slice.exclusive_access();
        if matches!(slot, SliceState::Returned(..)) {
            let SliceState::Returned(a0, pending) = core::mem::replace(slot, SliceState::Idle)
                else { unreachable!() };
            return Poll::Ready((a0, pending));
        }
        poll_slice(task, cx)
    })
}

// Keep the synchronous dispatcher separate from the general syscall
// coroutine. All entries after sleeping perform the same VM revalidation
// and never reuse a previous interrupt-free return hint.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn poll_slice(task: &Arc<TaskControlBlock>, cx: &mut Context<'_>)
    -> Poll<(usize, Option<crate::trap::PendingTrap>)>
{
    use crate::{syscall::StreamIo, trap::PendingTrap};
    use core::sync::atomic::Ordering;
    let current: &TaskControlBlock = task;
    let slot = task.slice.exclusive_access();
    let resumed = if let SliceState::Pipe(saved, file, raw) = slot {
        // Retry in place. Only this poller can touch the slot. A spurious
        // wake retains exactly the same file pin and raw coordinates, and
        // no path retains a borrow across Pending. On completion close
        // the pin before checking for preemption or returning to userspace.
        let old_a0 = *saved;
        let result = core::task::ready!(StreamIo::retry_pipe(file, *raw, current, cx));
        *slot = SliceState::Idle;
        Some((old_a0, result))
    } else if let SliceState::Futex(saved, key) = slot {
        let old_a0 = *saved;
        let result = crate::syscall::futex::finish_wait(current, *key);
        *slot = SliceState::Idle;
        Some((old_a0, result))
    } else if let SliceState::Waiting(saved, op) = slot {
        let old_a0 = *saved;
        let result = match op {
            StreamIo::Datagram(..) => match op.finish_datagram_wait() {
                Some(result) => result,
                None => {
                    // Only the uncommon NIC/spurious wake needs the full
                    // buffered receive. Keep the socket pinned across it.
                    let SliceState::Waiting(_, op) = core::mem::replace(
                        slot, SliceState::Idle,
                    ) else { unreachable!() };
                    return Poll::Ready((old_a0, Some(PendingTrap::Stream(op))));
                }
            },
            _ => core::task::ready!(op.retry_registered(current, cx)),
        };
        // Last close may wake another task. Drop before preemption.
        *slot = SliceState::Idle;
        Some((old_a0, result))
    } else {
        None
    };
    if let Some((old_a0, result)) = resumed {
        let value = result.unwrap_or_else(|e| -e.code());
        current.get_trap_cx().set_ret_nth(0, value as usize);
        if value == -SysError::EINTR.code() {
            return Poll::Ready((old_a0, Some(PendingTrap::Interrupted)));
        }
        if current.signal_work.load(Ordering::Acquire) || leave_user_loop(current) {
            return Poll::Ready((old_a0, None));
        }
    }
    // Re-entry after a sleep never inherits a cached identity.
    let mut repeat_identity = false;
    let mut allow_checked = false;
    loop {
        let old_a0 = trap_return(current, repeat_identity, allow_checked);
        allow_checked = true;
        match crate::trap::enter_user_trap(task, old_a0) {
            Some(PendingTrap::Identity) => repeat_identity = true,
            Some(PendingTrap::Stream(op @ StreamIo::Datagram(..))) => {
                current.set_interruptable();
                if crate::net::udp::check_socket_signal().is_ok() {
                    *task.slice.exclusive_access() = SliceState::Waiting(old_a0, op);
                    return Poll::Pending;
                }
                current.set_running();
                current.get_trap_cx().set_ret_nth(0, (-SysError::EINTR.code()) as usize);
                return Poll::Ready((old_a0, Some(PendingTrap::Interrupted)));
            }
            Some(PendingTrap::Futex(key)) => {
                // start_wait already installed the waker. As with
                // suspend_now, the very next poll completes this wait.
                *task.slice.exclusive_access() = SliceState::Futex(old_a0, key);
                return Poll::Pending;
            }
            Some(PendingTrap::Pipe(file, raw))
            | Some(PendingTrap::Stream(StreamIo::PipeRead(file, raw))) => {
                if StreamIo::arm_registered(current).is_pending() {
                    *task.slice.exclusive_access() = SliceState::Pipe(old_a0, file, raw);
                    return Poll::Pending;
                }
                drop(file);
                current.get_trap_cx().set_ret_nth(0, (-SysError::EINTR.code()) as usize);
                return Poll::Ready((old_a0, Some(PendingTrap::Interrupted)));
            }
            Some(PendingTrap::Stream(op @ (
                StreamIo::Read(_, _, true) | StreamIo::Write(_, _, true)
                | StreamIo::SocketRead(..) | StreamIo::SocketWrite(..)
            ))) => {
                if StreamIo::arm_registered(current).is_pending() {
                    *task.slice.exclusive_access() = SliceState::Waiting(old_a0, op);
                    return Poll::Pending;
                }
                drop(op);
                current.get_trap_cx().set_ret_nth(0, (-SysError::EINTR.code()) as usize);
                return Poll::Ready((old_a0, Some(PendingTrap::Interrupted)));
            }
            Some(work) => return Poll::Ready((old_a0, Some(work))),
            None => repeat_identity = false,
        }
        if leave_user_loop(current) { return Poll::Ready((old_a0, None)); }
        if current.signal_work.load(Ordering::Acquire) {
            // We just acquired the work flag. No suspension or other
            // consumer can intervene before this delivery on UP.
            task.handle_pending_signals(false, old_a0);
            repeat_identity = false;
            allow_checked = false;
            if leave_user_loop(current) {
                return Poll::Ready((old_a0, Some(PendingTrap::Delivered)));
            }
        }
    }
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn leave_user_loop(task: &TaskControlBlock) -> bool {
    let status = task.task_status.load(core::sync::atomic::Ordering::Acquire);
    status == TaskStatus::Zombie as usize || status == TaskStatus::Stopped as usize
        || executor::needs_preemption(task)
}

///The main part of process execution and scheduling
///Loop `fetch_task` to get the process that needs to run, and switch the process 
pub async fn run_tasks(task: Arc<TaskControlBlock>) {  
    #[cfg(feature = "smp")]
    task.set_waker(get_waker().await);
    loop {
        // On UP a synchronous slice can already have trapped before the
        // first coroutine poll. Consume that result exactly once before
        // considering the next user entry, including a stop or preemption.
        #[cfg(not(feature = "smp"))]
        let returned = matches!(task.slice.get_ref(), SliceState::Returned(..));
        #[cfg(feature = "smp")]
        let returned = false;
        if !returned {
            // check current task status before return
            match task.get_status() {
                TaskStatus::Zombie => break,
                TaskStatus::Stopped => {
                    task.check_and_handle(false, 0);
                    if task.is_stopped() {
                        suspend_now().await;
                    }
                    continue;
                }
                _ => {}
            }

            // A kernel-mode timer IRQ can wake a real-time thread during a syscall.
            // Yield here, after syscall locks have been released, before returning to userspace.
            #[cfg(feature = "smp")]
            if task.cpu_allowed() & (1 << current_processor_id()) == 0 {
                crate::utils::yield_now().await;
                continue;
            }
            if executor::higher_priority_ready(&task) {
                if task.is_fifo() {
                    task.mark_fifo_preemption();
                }
                crate::utils::yield_now().await;
                continue;
            }
            if executor::time_slice_elapsed(&task) {
                crate::utils::yield_now().await;
                continue;
            }
        }
        #[cfg(not(feature = "smp"))]
        let (old_a0, pending) = run_slice(&task).await;
        #[cfg(feature = "smp")]
        let (old_a0, pending) = {
            trap_return(&task, false, false);
            match task.get_status() {
                TaskStatus::Zombie => break,
                TaskStatus::Stopped => suspend_now().await,
                _ => {}
            }
            // A stop can suspend this task after the trap. Fetch its
            // current frame again after resuming on SMP.
            let old_a0 = task.get_trap_cx().ret_nth(0);
            (old_a0, crate::trap::enter_user_trap(&task, old_a0))
        };

        let is_interrupted = match pending {
            None => false,
            #[cfg(not(feature = "smp"))]
            Some(crate::trap::PendingTrap::Delivered) => continue,
            #[cfg(not(feature = "smp"))]
            Some(crate::trap::PendingTrap::Interrupted) => true,
            // Park only the stream state for socket waits and cooperative
            // yields. The general syscall future includes unrelated timers,
            // IPC and filesystem buffers which a pending stream never uses.
            #[cfg(not(feature = "smp"))]
            Some(crate::trap::PendingTrap::Stream(crate::syscall::StreamIo::Sent(bytes))) => {
                crate::utils::yield_now().await;
                task.get_trap_cx().set_ret_nth(0, bytes);
                false
            }
            #[cfg(not(feature = "smp"))]
            Some(crate::trap::PendingTrap::Stream(crate::syscall::StreamIo::Datagram(socket, ptr, cap, name, namelen))) => {
                let result = crate::syscall::net::resume_datagram(socket, ptr, cap, name, namelen)
                    .await.unwrap_or_else(|e| -e.code());
                task.get_trap_cx().set_ret_nth(0, result as usize);
                result == -SysError::EINTR.code()
            }
            #[cfg(not(feature = "smp"))]
            Some(crate::trap::PendingTrap::Stream(op)) => {
                let result = op.resume().await.unwrap_or_else(|e| -e.code());
                task.get_trap_cx().set_ret_nth(0, result as usize);
                result == -SysError::EINTR.code()
            }
            Some(work) => crate::trap::handle_pending_trap(work).await,
        };

        // Without pending signals, the status check at the head of the
        // loop handles stop and exit before returning to user mode.
        if !task.signal_work.load(core::sync::atomic::Ordering::Acquire) {
            continue;
        }
        match task.get_status() {
            TaskStatus::Zombie => break,
            TaskStatus::Stopped => suspend_now().await,
            _ => {}
        }

        task.check_and_handle(is_interrupted, old_a0);
    }

    finish_task(&task);
}

#[inline]
fn finish_task(task: &Arc<TaskControlBlock>) {
    // Exit has finished clearing the child TID and releasing robust futexes.
    // Keep the group leader for its parent's wait, and release exited threads.
    if !task.is_leader() {
        task.with_mut_thread_group(|group| group.remove(task));
        TASK_MANAGER.remove_task(task.tid());
    }
}

/// spawn a new async user task
pub fn spawn_user_task(task: Arc<TaskControlBlock>){
    //info!("now in spawn_user_task");
    #[cfg(not(feature = "smp"))]
    executor::spawn_detached(LocalUserFuture::new(task));
    #[cfg(feature = "smp")]
    {
        let future = UserTaskFuture::new(task.clone(), run_tasks(task));
        let (runnable, user_task) = executor::spawn(future);
        runnable.schedule();
        user_task.detach();
    }
}

///spawn a new async kernel task, doing for kernel init work such as initproc
pub fn spawn_kernel_task<F: Future<Output = ()> + Send + 'static>(kernel_task: F) {
    //info!("now in spawn_kernel_task");
    let future = KernelTaskFuture::new(kernel_task);
    let (runnable, task) = executor::kernel_spawn(future);
    runnable.schedule();
    task.detach();
}
