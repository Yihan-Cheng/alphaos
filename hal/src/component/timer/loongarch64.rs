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
        // Allow sub-millisecond high-resolution timers (>= 500us) while keeping
        // a safe floor so timer interrupts never starve ll.w/sc.w atomic loops.
        let min_delta = (Timer::get_timer_freq() / 2000).max(5_000);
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