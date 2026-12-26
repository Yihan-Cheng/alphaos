#![no_std]
#![no_main]

use user_lib::{execve, exit, fork, kill, shutdown, waitpid, waitpid_nb, yield_};

const BUSYBOX_PATHS: [&str; 4] = ["/musl/busybox", "/busybox", "/bin/busybox", "/glibc/busybox"];
const DIRS: [&str; 3] = ["/", "/musl", "/glibc"];
const GROUPS: [&str; 12] = [
    "basic",
    "busybox",
    "lua",
    "libctest",
    "cyclictest",
    "netperf",
    "iperf",
    "libcbench",
    "ltp",
    "lmbench",
    "iozone",
    "extra",
];
#[cfg(target_arch = "riscv64")]
const ARCH_ENV: &str = "ALPHAOS_ARCH=riscv64";
#[cfg(target_arch = "loongarch64")]
const ARCH_ENV: &str = "ALPHAOS_ARCH=loongarch64";

const RUN_SUITES: &str = include_str!("contest_init.sh");
const RUN_LTP: &str = include_str!("contest_ltp.sh");
const EXTRA_LTP_CASES: &str = include_str!("contest_ltp_extra.txt");
const EINTR: isize = -4;

fn run_stage(mode: &str, directory: &str, runtime: &str) -> i32 {
    let child = fork();
    if child == 0 {
        for path in BUSYBOX_PATHS {
            execve(
                path,
                &[
                    "busybox",
                    "sh",
                    "-c",
                    RUN_SUITES,
                    path,
                    mode,
                    directory,
                    RUN_LTP,
                    EXTRA_LTP_CASES,
                    runtime,
                ],
                &["PATH=/bin:/usr/bin", "HOME=/", "TERM=dumb", ARCH_ENV],
            );
        }
        user_lib::println!("[contest-init] cannot start a BusyBox shell");
        exit(1);
    }
    if child < 0 {
        return -1;
    }
    // A sleeping sibling leaves the benchmark CPUs alone. PID 1 still
    // reaps orphans while waiting. Cleanup kills the timer as well.
    let limit = match mode {
        "iozone" => 600,
        "lmbench" => 1200,
        "netperf" | "iperf" => 300,
        _ => 0,
    };
    let guard = if limit == 0 { -1 } else { fork() };
    if guard == 0 {
        let mut result = user_lib::sleep_seconds(limit);
        while result == EINTR {
            result = user_lib::sleep_seconds(limit);
        }
        exit(if result == 0 { 124 } else { 125 });
    }
    if guard < 0 && limit != 0 {
        user_lib::println!("[contest-init] cannot arm timeout for {} {}", mode, directory);
    }
    let child_status = loop {
        let mut st = 0;
        let waited = waitpid(-1isize as usize, &mut st);
        if waited == child {
            break st;
        }
        if guard > 0 && waited == guard {
            user_lib::println!("[contest-init] {} {} watchdog exited, status {} (limit {}s)", mode, directory, st, limit);
            break 124 << 8;
        }
        if waited < 0 && waited != EINTR {
            break -1;
        }
    };
    // Terminate any stray background daemons/orphans (e.g. iperf3 -s -D, hackbench, LTP workers)
    // and reap all remaining zombies without ever deadlocking PID 1.
    let _ = kill(-1, 9);
    let mut idle_rounds = 0usize;
    loop {
        let mut st = 0;
        let waited = waitpid_nb(-1, &mut st);
        if waited > 0 {
            idle_rounds = 0;
            continue;
        }
        if waited == EINTR {
            continue;
        }
        if waited < 0 {
            // ECHILD: zero children remain.
            break;
        }
        // waited == 0: some killed child is still winding down; yield briefly.
        idle_rounds += 1;
        if idle_rounds >= 256 {
            break;
        }
        if idle_rounds == 64 {
            let _ = kill(-1, 9);
        }
        yield_();
    }
    child_status
}

#[no_mangle]
fn main() -> i32 {
    #[cfg(embedded_mkfs_ext)]
    if !install_file("/tmp/alphaos-mkfs-ext\0", include_bytes!(env!("ALPHAOS_MKFS_EXT"))) {
        user_lib::println!("[contest-init] failed to install the ext formatter");
    }
    #[cfg(embedded_sched_compat)]
    if !install_file("/tmp/libalpha_sched.so\0", include_bytes!(env!("ALPHAOS_SCHED_COMPAT"))) {
        user_lib::println!("[contest-init] failed to install LA64 scheduler support");
    }
    // Never select a stale or partially installed runtime as an interpreter.
    #[cfg(embedded_musl_rt)]
    let runtime = if install_file("/tmp/alphaos-musl.so\0", include_bytes!(env!("ALPHAOS_MUSL_RT"))) {
        "/tmp/alphaos-musl.so"
    } else {
        user_lib::println!("[contest-init] cannot install musl, using image runtime");
        "/musl/lib/libc.so"
    };
    #[cfg(not(embedded_musl_rt))]
    let runtime = "/musl/lib/libc.so";
    let mut overall_status = run_stage("setup", "/", runtime);
    if overall_status != 0 {
        user_lib::println!("[contest-init] setup failed with status: {}", overall_status);
    } else {
        for group in GROUPS {
            for dir in DIRS {
                let st = run_stage(group, dir, runtime);
                if st != 0 {
                    overall_status = st;
                }
            }
        }
        user_lib::println!("[contest-init] test runner wait status: {}", overall_status);
    }
    shutdown();
    loop {
        yield_();
    }
}

#[cfg(any(embedded_mkfs_ext, embedded_sched_compat, embedded_musl_rt))]
fn install_file(path: &str, bytes: &[u8]) -> bool {
    use user_lib::{close, open_with_mode, write, OpenFlags};

    let flags = OpenFlags::WRONLY | OpenFlags::EXCL | OpenFlags::CREATE;
    let fd = open_with_mode(path, flags, 0o755);
    if fd < 0 {
        return false;
    }
    let fd = fd as usize;
    let mut written = 0;
    while written < bytes.len() {
        let end = (written + 16384).min(bytes.len());
        let count = write(fd, &bytes[written..end], end - written);
        if count == EINTR {
            continue;
        }
        if count <= 0 {
            close(fd);
            return false;
        }
        written += count as usize;
    }
    close(fd) == 0
}
