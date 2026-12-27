// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
mod uart;

use core::sync::atomic::{AtomicBool, Ordering};
use crate::util::sie_guard::SieGuard;

#[macro_export]
/// print string macro
macro_rules! print {
    ($fmt: literal $(, $($arg: tt)+)?) => {
        $crate::console::_print(format_args!($fmt $(, $($arg)+)?));
    }
}

#[macro_export]
/// println string macro
macro_rules! println {
    () => {
        $crate::console::_print("\n");
    };
    ($fmt: literal $(, $($arg: tt)+)?) => {
        $crate::console::_print(format_args!(concat!($fmt, "\n") $(, $($arg)+)?));
    }
}

/// every arch needs to impl core::fmt::Write for Stdout
struct Stdout;

/// Stdout mutex
static STDOUT_MUTEX: AtomicBool = AtomicBool::new(false); 

/// Serialize complete writes from both kernel logging and the user TTY.
/// The callback must not recursively print or suspend.
pub fn with_stdout_lock<T>(write: impl FnOnce() -> T) -> T {
    loop {
        let _sie_guard = SieGuard::new();
        if STDOUT_MUTEX.compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            let result = write();
            STDOUT_MUTEX.store(false, Ordering::Release);
            return result;
        }
    }
}

pub fn _print(args: core::fmt::Arguments) {
    with_stdout_lock(|| core::fmt::Write::write_fmt(&mut Stdout, args).unwrap());
}


struct Logger;

impl log::Log for Logger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let color = match record.level() {
            log::Level::Error => 31, // Red
            log::Level::Warn => 93,  // BrightYellow
            log::Level::Info => 34,  // Blue
            log::Level::Debug => 32, // Green
            log::Level::Trace => 90, // BrightBlack
        };
        println!(
            "\u{1B}[{}m[{:>5}] {}\u{1B}[0m",
            color,
            record.level(),
            record.args(),
        );
    }
    fn flush(&self) {}
}


pub fn init() {
    static LOGGER: Logger = Logger;
    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(match option_env!("LOG") {
        Some("ERROR") => log::LevelFilter::Error,
        Some("WARN") => log::LevelFilter::Warn,
        Some("INFO") => log::LevelFilter::Info,
        Some("DEBUG") => log::LevelFilter::Debug,
        Some("TRACE") => log::LevelFilter::Trace,
        _ => log::LevelFilter::Info,
    });
}


#[cfg(target_arch = "riscv64")]
mod riscv64;

#[cfg(target_arch = "riscv64")]
#[allow(unused)]
pub use riscv64::*;

#[cfg(target_arch = "loongarch64")]
mod loongarch64;

#[cfg(target_arch = "loongarch64")]
#[allow(unused)]
pub use loongarch64::*;
