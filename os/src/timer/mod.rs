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
    let cycles = Timer::read() as u128;
    let freq = Timer::get_timer_freq() as u128;
    (cycles / freq) as usize
}

/// get current time in milliseconds
pub fn get_current_time_ms() -> usize {
    let cycles = Timer::read() as u128;
    let freq = Timer::get_timer_freq() as u128;
    ((cycles * MSEC_PER_SEC as u128) / freq) as usize
}

/// get current time in microseconds
pub fn get_current_time_us() -> usize {
    let cycles = Timer::read() as u128;
    let freq = Timer::get_timer_freq() as u128;
    ((cycles * USEC_PER_SEC as u128) / freq) as usize
}
/// get current time in nanoseconds
pub fn get_current_time_ns() -> usize {
    let cycles = Timer::read() as u128;
    let freq = Timer::get_timer_freq() as u128;
    ((cycles * NSEC_PER_SEC as u128) / freq) as usize
}

/// get current time in duration
pub fn get_current_time_duration() -> Duration {
    let mut cycles = Timer::read() as u64;
    let freq = Timer::get_timer_freq() as u64;
    let secs = cycles / freq;
    cycles = cycles % freq;
    let nanos =((cycles as u128 * NSEC_PER_SEC as u128) / freq as u128) as u32;
    Duration::new(secs, nanos)
}

/// set the next timer interrupt dynamically aligned to the earliest pending timer
pub fn set_next_trigger() {
    let now = get_current_time();
    let freq = Timer::get_timer_freq();
    let max_delta = freq / TICKS_PER_SEC;
    let min_delta = (freq / 4000).max(2_000);
    let delta = if let Some(next_expire) = timer::TIMER_MANAGER.next_expire() {
        let now_dur = get_current_time_duration();
        if next_expire > now_dur {
            let remain_ns = (next_expire - now_dur).as_nanos();
            let remain_ticks = ((remain_ns * freq as u128) / NSEC_PER_SEC as u128) as usize;
            remain_ticks.clamp(min_delta, max_delta)
        } else {
            min_delta
        }
    } else {
        max_delta
    };
    Timer::set_timer(now + delta);
}
