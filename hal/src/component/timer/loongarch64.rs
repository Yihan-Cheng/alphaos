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
        // Leave enough cycles to program the CSR even for an expired deadline.
        let delta = timer.saturating_sub(cur).max(10_000);
        let init_val = (delta + 3) & !3;
        let tcfg_val = init_val | 1; // En=1, Periodic=0
        unsafe {
            core::arch::asm!("csrwr {}, 0x41", in(reg) tcfg_val);
        }
    }

    fn get_timer_freq() -> usize {
        loongArch64::time::get_timer_freq()
    }
}