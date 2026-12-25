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

/// One poll can complete many synchronous traps. Only an actual
/// stream wait goes through the resume loop. Keep the file pinned
/// until the final poll and revalidate its user range on each retry.
#[cfg(not(feature = "smp"))]
fn run_slice(task: &Arc<TaskControlBlock>)
    -> impl Future<Output = (usize, Option<crate::trap::PendingTrap>)> + '_
{
    use crate::{syscall::StreamIo, trap::PendingTrap};
    use core::sync::atomic::Ordering;
    let current: &TaskControlBlock = task;
    let mut waiting = None;
    core::future::poll_fn(move |cx| 'resume: loop {
        if let Some((saved, op)) = waiting.as_mut() {
            let result: crate::syscall::SysResult = core::task::ready!(Future::poll(Pin::new(op), cx));
            let old_a0 = *saved;
            // Last close may wake another task. Drop before preemption.
            waiting = None;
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
        loop {
            trap_return(current, repeat_identity);
            let old_a0 = current.get_trap_cx().ret_nth(0);
            repeat_identity = false;
            match crate::trap::enter_user_trap(task, &mut repeat_identity) {
                Some(PendingTrap::Stream(op @ (
                    StreamIo::Read(_, _, true) | StreamIo::Write(_, _, true)
                ))) => {
                    waiting = Some((old_a0, op.finish_registered()));
                    continue 'resume;
                }
                Some(work) => return Poll::Ready((old_a0, Some(work))),
                None => {}
            }
            if leave_user_loop(current) { return Poll::Ready((old_a0, None)); }
            if current.signal_work.load(Ordering::Acquire) {
                task.check_and_handle(false, old_a0);
                repeat_identity = false;
                if leave_user_loop(current) {
                    return Poll::Ready((old_a0, Some(PendingTrap::Delivered)));
                }
            }
        }
    })
}

#[cfg(not(feature = "smp"))]
#[inline(always)]
fn leave_user_loop(task: &TaskControlBlock) -> bool {
    let status = task.task_status.load(core::sync::atomic::Ordering::Acquire);
    status == TaskStatus::Zombie as usize || status == TaskStatus::Stopped as usize
        || executor::higher_priority_ready(task) || executor::time_slice_elapsed(task)
}

///The main part of process execution and scheduling
///Loop `fetch_task` to get the process that needs to run, and switch the process 
pub async fn run_tasks(task: Arc<TaskControlBlock>) {  
    //info!("into run_tasks");
    task.set_waker(get_waker().await);
    /*info!(
        "into task loop, sepc {:#x}, trap cx addr {:#x}",
        current_task().unwrap().inner_exclusive_access().get_trap_cx().sepc,
        current_task().unwrap().inner_exclusive_access().get_trap_cx() as *const TrapContext as usize,
    );*/
    loop {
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
        #[cfg(not(feature = "smp"))]
        let (old_a0, pending) = run_slice(&task).await;
        #[cfg(feature = "smp")]
        let (old_a0, pending) = {
            trap_return(&task, false);
            match task.get_status() {
                TaskStatus::Zombie => break,
                TaskStatus::Stopped => suspend_now().await,
                _ => {}
            }
            (task.get_trap_cx().ret_nth(0), crate::trap::enter_user_trap(&task, &mut false))
        };

        let is_interrupted = match pending {
            None => false,
            #[cfg(not(feature = "smp"))]
            Some(crate::trap::PendingTrap::Delivered) => continue,
            #[cfg(not(feature = "smp"))]
            Some(crate::trap::PendingTrap::Interrupted) => true,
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

    // Exit has finished clearing the child TID and releasing robust futexes.
    // Keep the group leader for its parent's wait, and release exited threads.
    if !task.is_leader() {
        task.with_mut_thread_group(|group| group.remove(&task));
        TASK_MANAGER.remove_task(task.tid());
    }
}

/// spawn a new async user task
pub fn spawn_user_task(task: Arc<TaskControlBlock>){
    //info!("now in spawn_user_task");
    let future = UserTaskFuture::new(task.clone(), run_tasks(task));
    let (runnable, user_task) = executor::spawn(future);
    runnable.schedule();
    user_task.detach();
}

///spawn a new async kernel task, doing for kernel init work such as initproc
pub fn spawn_kernel_task<F: Future<Output = ()> + Send + 'static>(kernel_task: F) {
    //info!("now in spawn_kernel_task");
    let future = KernelTaskFuture::new(kernel_task);
    let (runnable, task) = executor::kernel_spawn(future);
    runnable.schedule();
    task.detach();
}
