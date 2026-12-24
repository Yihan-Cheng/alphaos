// Some LA64 musl releases expose these POSIX entry points as ENOSYS stubs.
// Use Linux's per-thread scheduler ABI. libc syscall() translates negative
// kernel returns to -1 and errno; no local shadow policy or priority.
#define _GNU_SOURCE
#include <sched.h>
#include <sys/syscall.h>
#include <unistd.h>

int sched_getparam(pid_t tid, struct sched_param *param)
{
    return syscall(SYS_sched_getparam, (long)tid, param);
}

int sched_setparam(pid_t tid, const struct sched_param *param)
{
    return syscall(SYS_sched_setparam, (long)tid, param);
}

int sched_getscheduler(pid_t tid)
{
    return syscall(SYS_sched_getscheduler, (long)tid);
}

int sched_setscheduler(pid_t tid, int policy, const struct sched_param *param)
{
    return syscall(SYS_sched_setscheduler, (long)tid, (long)policy, param);
}
