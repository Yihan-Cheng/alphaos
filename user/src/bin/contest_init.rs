#![no_std]
#![no_main]

use user_lib::{execve, fork, shutdown, waitpid, yield_};

const BUSYBOX_PATHS: [&str; 4] = ["/musl/busybox", "/busybox", "/bin/busybox", "/glibc/busybox"];
#[cfg(target_arch = "riscv64")]
const ARCH_ENV: &str = "ALPHAOS_ARCH=riscv64";
#[cfg(target_arch = "loongarch64")]
const ARCH_ENV: &str = "ALPHAOS_ARCH=loongarch64";

const RUN_SUITES: &str = include_str!("contest_init.sh");

const RUN_LTP: &str = include_str!("contest_ltp.sh");
const EXTRA_LTP_CASES: &str = include_str!("contest_ltp_extra.txt");
const EINTR: isize = -4;

#[no_mangle]
fn main() -> i32 {
    let child = fork();
    if child == 0 {
        for path in BUSYBOX_PATHS {
            execve(
                path,
                &["busybox", "sh", "-c", RUN_SUITES, path, RUN_LTP, EXTRA_LTP_CASES],
                &["PATH=/bin:/usr/bin", "HOME=/", "TERM=dumb", ARCH_ENV],
            );
        }
        user_lib::println!("[contest-init] cannot start a BusyBox shell");
        return 1;
    }
    let mut status = 0;
    let waited = if child < 0 {
        child
    } else {
        loop {
            let waited = waitpid(child as usize, &mut status);
            if waited != EINTR {
                break waited;
            }
        }
    };
    if child < 0 || waited != child {
        user_lib::println!("[contest-init] could not wait for the test runner");
    } else {
        user_lib::println!("[contest-init] test runner wait status: {}", status);
    }
    shutdown();
    loop {
        yield_();
    }
}
