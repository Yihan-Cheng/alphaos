use core::time::Duration;

use hal::timer::{Timer, TimerHal};

// Charge raw ticks at trap and scheduler boundaries. Convert only for readers
// of CPU clocks, retaining sub-nanosecond fractions across short intervals.
fn duration(ticks: usize) -> Duration {
    let hz = Timer::get_timer_freq();
    Duration::new((ticks / hz) as u64, super::scale_ticks(ticks % hz, super::NSEC_PER_SEC, hz) as u32)
}

/// Time recoder for events in tasks and kernel functions
/// Todo:need to distinguish time for calculating cpu usage, time for IO or NET, time for sleeping, etc.
pub struct TimeRecorder {
    /// user time duration
    user_time: usize,
    /// kernel time duration
    kernel_time: usize,
    /// kernel time start
    kernel_start: usize,
    /// user time start
    user_start: usize,
    // Last involuntary user-mode switch (instruction address, timer ticks).
    last_preemption: Option<(usize, usize)>,
    /// for a parent task need to record the child task's time
    /// child user time Duration
    child_user_time: Duration,
    /// child kernel time Duration
    child_kernel_time: Duration,
}

impl TimeRecorder {
    /// new cosnt TimeRecorder
    pub const fn new() -> Self {
        Self {
            user_time: 0,
            kernel_time: 0,
            kernel_start: 0,
            user_start: 0,
            last_preemption: None,
            child_user_time: Duration::ZERO,
            child_kernel_time: Duration::ZERO,
        }
    }
    /// A short deadline can expire while restoring the next task. If the
    /// same instruction is interrupted twice within a normal quantum, allow
    /// one retry. Consume the guard so even a one-instruction loop must yield.
    pub fn preempt_on_timer(&mut self, pc: usize) -> bool {
        // set_next_trigger just refreshed the counter for this interrupt.
        let now = super::get_coarse_time_ticks();
        if let Some((prev_pc, prev_ticks)) = self.last_preemption.take() {
            if prev_pc == pc && now.wrapping_sub(prev_ticks) < Timer::get_timer_freq() / super::TICKS_PER_SEC {
                return false;
            }
        }
        self.last_preemption = Some((pc, now));
        true
    }

    /// return a pair for user and kernel time
    pub fn time_pair(&self) -> (Duration, Duration) {
        (self.user_time(), self.kernel_time())
    }
    /// return a pair for child user and kernel time
    pub fn child_time_pair(&self) -> (Duration, Duration) {
        (self.child_user_time, self.child_kernel_time)
    }
    
    #[inline]
    /// user time method
    pub fn user_time(&self) -> Duration {
        duration(self.user_time)
    }
    #[inline]
    /// kernel time method
    pub fn kernel_time(&self) -> Duration {
        let now = Timer::read();
        super::update_coarse_ticks(now);
        let extra = if self.kernel_start != 0 && now > self.kernel_start {
            now - self.kernel_start
        } else {
            0
        };
        duration(self.kernel_time + extra)
    } 
    /// time for cacluating cpu usage
    pub fn processor_time(&self) -> Duration {
        duration(self.kernel_time + self.user_time)
    }
    /// for parent task to update child task's time
    pub fn update_child_time(&mut self, (child_user_time, child_kernel_time): (Duration, Duration)) {
        self.child_user_time += child_user_time;
        self.child_kernel_time += child_kernel_time;
    }
    /// for switch_to_current_task recording 
    #[inline(always)]
    pub fn record_switch_in(&mut self) {
        self.kernel_start = super::get_coarse_time_ticks();
    }
    /// for switch_out_current_task recording
    #[inline(always)]
    pub fn record_switch_out(&mut self) {
        let current_time = super::get_coarse_time_ticks();
        self.kernel_time += current_time.saturating_sub(self.kernel_start);
    }
    /// for trap recording: from user to kernel
    #[inline(always)]
    pub fn record_trap(&mut self){
        let current_time = super::get_coarse_time_ticks();
        self.kernel_start = current_time;
        self.user_time += current_time.saturating_sub(self.user_start);
    }
    /// for trap_return recording: form kernel to user
    #[inline(always)]
    pub fn record_trap_return(&mut self){
        let current_time = super::get_coarse_time_ticks();
        // Only charge time since trap entry or the latest resumption.
        self.kernel_time += current_time.saturating_sub(self.kernel_start);
        self.user_start = current_time;
    }
}