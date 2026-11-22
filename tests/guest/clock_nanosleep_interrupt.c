#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t caught;

static void on_signal(int signal)
{
    caught = signal;
}

static long long nanos(struct timespec t)
{
    return (long long)t.tv_sec * 1000000000 + t.tv_nsec;
}

static int run_case(int absolute, int raw)
{
    static const struct timespec sentinel = {7777, 888};
    struct timespec end, start, request = {10, 0}, remaining = sentinel;
    caught = 0;
    pid_t parent = getpid();
    pid_t sender = fork();
    if (sender < 0)
        return 1;
    if (sender == 0) {
        struct timespec delay = {0, 150000000};
        _exit(nanosleep(&delay, NULL) || kill(parent, SIGINT));
    }

    if (clock_gettime(CLOCK_MONOTONIC, &start))
        return 1;
    clockid_t clock = absolute ? CLOCK_MONOTONIC : CLOCK_REALTIME;
    if (absolute) {
        request = start;
        request.tv_sec += 10;
    }
    errno = 0;
    int flags = absolute ? TIMER_ABSTIME : 0;
    long result = raw ? syscall(SYS_clock_nanosleep, clock, flags, &request, &remaining)
                      : clock_nanosleep(clock, flags, &request, &remaining);
    int error = errno;
    if (clock_gettime(CLOCK_MONOTONIC, &end))
        return 1;
    int status = -1;
    if (waitpid(sender, &status, 0) != sender)
        return 1;

    long long elapsed = nanos(end) - nanos(start);
    printf("SLEEP_INTR %s %s rc=%ld errno=%d elapsed_ns=%lld rem=%ld.%09ld caught=%d child=%d\n",
           absolute ? "absolute" : "relative", raw ? "raw" : "libc", result, error, elapsed,
           remaining.tv_sec, remaining.tv_nsec, (int)caught, status);
    if ((raw ? (result != -1 || error != EINTR) : result != EINTR) ||
        caught != SIGINT || status != 0 || elapsed <= 0 || elapsed >= 5000000000LL)
        return 1;
    if (absolute)
        return remaining.tv_sec != sentinel.tv_sec || remaining.tv_nsec != sentinel.tv_nsec;
    return remaining.tv_sec < 0 || remaining.tv_nsec < 0 || remaining.tv_nsec >= 1000000000 ||
           nanos(remaining) <= 0 || nanos(remaining) >= nanos(request) ||
           nanos(request) - nanos(remaining) - elapsed > 50000000 ||
           elapsed + nanos(remaining) - nanos(request) > 50000000;
}

int main(void)
{
    struct sigaction action = { .sa_handler = on_signal, .sa_flags = SA_RESTART };
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGINT, &action, NULL))
        return 1;
    int failed = 0;
    for (int absolute = 0; absolute <= 1; ++absolute)
        for (int raw = 0; raw <= 1; ++raw)
            failed |= run_case(absolute, raw);
    return failed;
}
