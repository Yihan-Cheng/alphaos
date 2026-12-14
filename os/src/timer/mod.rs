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

/// get current time in duration
pub fn get_current_time_duration() -> Duration {
    let cycles = Timer::read();
    let freq = Timer::get_timer_freq();
    let secs = cycles / freq;
    let nanos = scale_ticks(cycles % freq, NSEC_PER_SEC, freq);
    Duration::new(secs as u64, nanos as u32)
}

/// set the next timer interrupt dynamically aligned to the earliest pending timer
pub fn set_next_trigger() {
    let now = get_current_time();
    let freq = Timer::get_timer_freq();
    let max_delta = freq / TICKS_PER_SEC;
    let min_delta = (freq / 12_500).max(1);
    let delta = if let Some(next_expire) = timer::TIMER_MANAGER.next_expire() {
        // Derive the absolute counter value from the deadline, rounding up.
        // A second clock read here would introduce unnecessary early IRQs.
        let deadline = (next_expire.as_secs() as usize).saturating_mul(freq)
            .saturating_add((next_expire.subsec_nanos() as usize * freq).div_ceil(NSEC_PER_SEC));
        deadline.saturating_sub(now).clamp(min_delta, max_delta)
    } else {
        max_delta
    };
    Timer::set_timer(now + delta);
}
