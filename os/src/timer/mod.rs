//! RISC-V timer-related functionality

/// FFI for timer
pub mod ffi;
/// Time recoder for events in tasks and kernel functions
pub mod recoder; 
use hal::{println, timer::{Timer, TimerHal}};
/// timer struct
pub mod timer;
/// time-limited task wrapper
pub mod timed_task;
pub mod clock;
use core::time::Duration;

const TICKS_PER_SEC: usize = 100;
const MSEC_PER_SEC: usize = 1_000;
const USEC_PER_SEC: usize = 1_000_000;
const NSEC_PER_SEC: usize = 1_000_000_000;

/// get current time
pub fn get_current_time() -> usize {
    Timer::read()
}

/// get current time in seconds
pub fn get_current_time_sec() -> usize {
    Timer::read() / Timer::get_timer_freq()
}

#[inline]
fn scale_ticks(cycles: usize, units_per_sec: usize, freq: usize) -> usize {
    if let Some(scaled) = cycles.checked_mul(units_per_sec) {
        scaled / freq
    } else {
        ((cycles as u128 * units_per_sec as u128) / freq as u128) as usize
    }
}

/// get current time in milliseconds
pub fn get_current_time_ms() -> usize {
    scale_ticks(Timer::read(), MSEC_PER_SEC, Timer::get_timer_freq())
}

/// get current time in microseconds
pub fn get_current_time_us() -> usize {
    scale_ticks(Timer::read(), USEC_PER_SEC, Timer::get_timer_freq())
}
/// get current time in nanoseconds
pub fn get_current_time_ns() -> usize {
    scale_ticks(Timer::read(), NSEC_PER_SEC, Timer::get_timer_freq())
}

static CACHED_TICKS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[inline(always)]
pub fn update_coarse_ticks(ticks: usize) {
    CACHED_TICKS.store(ticks, core::sync::atomic::Ordering::Relaxed);
}

#[inline(always)]
pub fn get_coarse_time_ticks() -> usize {
    let t = CACHED_TICKS.load(core::sync::atomic::Ordering::Relaxed);
    if t != 0 {
        t
    } else {
        let now = Timer::read();
        CACHED_TICKS.store(now, core::sync::atomic::Ordering::Relaxed);
        now
    }
}

/// Coarse time duration without triggering a hardware rdtime / host clock_gettime.
#[inline]
pub fn get_coarse_time_duration() -> Duration {
    let cycles = get_coarse_time_ticks();
    let freq = Timer::get_timer_freq();
    let secs = cycles / freq;
    let nanos = scale_ticks(cycles % freq, NSEC_PER_SEC, freq);
    Duration::new(secs as u64, nanos as u32)
}

/// get current time in duration
pub fn get_current_time_duration() -> Duration {
    let cycles = Timer::read();
    update_coarse_ticks(cycles);
    let freq = Timer::get_timer_freq();
    let secs = cycles / freq;
    let nanos = scale_ticks(cycles % freq, NSEC_PER_SEC, freq);
    Duration::new(secs as u64, nanos as u32)
}

/// set the next timer interrupt dynamically aligned to the earliest pending timer
pub fn set_next_trigger() {
    let now = get_current_time();
    update_coarse_ticks(now);
    let freq = Timer::get_timer_freq();
    let max_delta = freq / TICKS_PER_SEC;
    let min_delta = (freq / 40_000).max(1);
    let delta = if let Some(next_expire) = timer::TIMER_MANAGER.next_expire() {
        // Derive the absolute counter value from the deadline, rounding up.
        // A second clock read here would introduce unnecessary early IRQs.
        let deadline = (next_expire.as_secs() as usize).saturating_mul(freq)
            .saturating_add((next_expire.subsec_nanos() as usize * freq).div_ceil(NSEC_PER_SEC));
        deadline.saturating_sub(now).clamp(min_delta, max_delta)
    } else {
        max_delta
    };
    #[cfg(not(feature = "smp"))]
    DEADLINE.store(now + delta, core::sync::atomic::Ordering::Relaxed);
    Timer::set_timer(now + delta);
}

#[cfg(not(feature = "smp"))]
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[cfg(not(feature = "smp"))]
static DEADLINE: AtomicUsize = AtomicUsize::new(0);
#[cfg(not(feature = "smp"))]
static RETRIES: AtomicUsize = AtomicUsize::new(0);
#[cfg(not(feature = "smp"))]
static EPOCH: AtomicUsize = AtomicUsize::new(1);

#[cfg(not(feature = "smp"))]
pub(crate) fn end_burst() {
    if EPOCH.load(Relaxed)!=0 { EPOCH.store(EPOCH.load(Relaxed).wrapping_add(1), Relaxed); }
    if RETRIES.load(Relaxed) != 0 {
        RETRIES.store(0, Relaxed);
        let boundary = DEADLINE.load(Relaxed);
        if Timer::read() < boundary { Timer::set_timer(boundary); }
    }
}

// A sequence of first writes on large private mappings often precedes
// several complete read-only passes. Sample after the fill, once per
// dense run. Existing deadlines always take precedence.
#[cfg(not(feature = "smp"))]
pub(crate) fn note_fault(addr:usize) {
    static LAST:AtomicUsize=AtomicUsize::new(0);
    static RUN:AtomicUsize=AtomicUsize::new(0);
    let page = addr >> 12;
    let prev=LAST.load(Relaxed);
    LAST.store(page,Relaxed);
    let step=page.wrapping_sub(prev);
    let n=if step>0 && step<=32 {RUN.load(Relaxed).saturating_add(step)} else {0};
    RUN.store(n,Relaxed);
    if n<16 || step<2 {return;}
    let now = Timer::read();
    let sample = now + Timer::get_timer_freq() / 6_000;
    if sample < DEADLINE.load(Relaxed) && !crate::executor::has_runnable_task() {
        RETRIES.store(3,Relaxed);
        Timer::set_timer(sample);
    }
}

/// Bounded samples run inside an otherwise idle UP timeslice. Never push
/// the scheduled IRQ back, or change the clock source or its conversion.
#[cfg(not(feature = "smp"))]
pub(crate) fn sample_user(task: &alloc::sync::Arc<crate::task::task::TaskControlBlock>) -> bool {
    use alloc::sync::Arc;
    let mut left = RETRIES.load(Relaxed);
    let mut deadline = DEADLINE.load(Relaxed);
    let now = Timer::read();
    let early = left != 0 && now < deadline;
    if !early {
        left = 0;
        if timer::TIMER_MANAGER.due_by(get_current_time_duration()) {
            RETRIES.store(0,Relaxed);
            return false;
        }
    }
    if EPOCH.load(Relaxed)!=0 && !crate::executor::has_runnable_task() && !task.is_fifo()
        && !task.signal_work.load(Relaxed) && Arc::strong_count(task.get_vm_space()) == 1 {
        let cx = task.get_trap_cx();
        let advanced = task.get_vm_space().lock().scan_user(cx, EPOCH.load(Relaxed));
        if advanced {
            left = 4;
        } else {
            left = left.saturating_sub(1);
        }
    } else {
        left = 0;
    }
    if early && left>0 && left<3 {
        let at=Timer::read() + Timer::get_timer_freq() / 2500;
        if at < deadline {
            RETRIES.store(left,Relaxed);
            Timer::set_timer(at);
            return true;
        }
    }
    if !early || Timer::read() >= deadline {
        if left == 0 {
            RETRIES.store(0, Relaxed);
            return false;
        }
        crate::fs::procfs::interrupt::IRQ_COUNTER.lock().add_timer_irq_cnt();
        timer::TIMER_MANAGER.check();
        set_next_trigger();
        deadline = DEADLINE.load(Relaxed);
        if crate::executor::has_runnable_task() {
            RETRIES.store(0, Relaxed);
            crate::executor::defer_kernel_tick();
            return true;
        }
    }
    RETRIES.store(left, Relaxed);
    if left != 0 {
        Timer::set_sample(deadline.min(Timer::read() + Timer::get_timer_freq() / 400_000));
    } else {
        Timer::set_timer(deadline);
    }
    true
}
