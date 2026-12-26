use loongArch64::register;

use crate::println;

use super::{TimerHal, Timer};

impl TimerHal for Timer {
    fn read() -> usize {
        let mut counter: usize;
        unsafe {
            core::arch::asm!(
            "rdtime.d {},{}",
            out(reg)counter,
            out(reg)_,
            );
        }
        counter
    }
    fn set_timer(timer: usize) {
        register::ticlr::clear_timer_interrupt();
        let cur = Timer::read();
        // Bound rapid retriggers while allowing short real-time sleeps.
        let min_delta = (Timer::get_timer_freq() / 40_000).max(2_500);
        let delta = if timer > cur && timer - cur >= min_delta {
            timer - cur
        } else {
            min_delta
        };
        let init_val = (delta + 3) & !3;
        let tcfg_val = init_val | 1; // En=1, Periodic=0
        unsafe {
            core::arch::asm!("csrwr {}, 0x41", in(reg) tcfg_val);
        }
    }

    fn set_sample(at:usize) {
        // Only the bounded extra samples use a shorter minimum. Ordinary
        // wakeups and scheduler ticks retain their existing clamp.
        register::ticlr::clear_timer_interrupt();
        let ticks = at.saturating_sub(Timer::read()).max(16);
        let cfg = ((ticks+3) & !3) | 1;
        unsafe { core::arch::asm!("csrwr {}, 0x41", in(reg) cfg); }
    }

    fn get_timer_freq() -> usize {
        // CPUCFG describes a fixed counter frequency on the virt board.
        use core::sync::atomic::{AtomicUsize, Ordering};
        static FREQUENCY: AtomicUsize = AtomicUsize::new(0);
        let cached = FREQUENCY.load(Ordering::Relaxed);
        if cached != 0 {
            return cached;
        }
        let frequency = loongArch64::time::get_timer_freq();
        FREQUENCY.store(frequency, Ordering::Relaxed);
        frequency
    }
}