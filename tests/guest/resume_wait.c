// Resume a stopped child, then interrupt a *registered* futex wait.
// A shared requeue proves that the signal arrived after registration.
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { dprintf(1, "RESUME FAIL line=%d errno=%d\n", __LINE__, errno); _exit(1); } } while (0)
static volatile sig_atomic_t seen;
static void handler(int n) { if (n == SIGUSR1) seen++; }

int main(void) {
    int *pair = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_ANONYMOUS | MAP_SHARED, -1, 0);
    CHECK(pair != MAP_FAILED);
    struct sigaction sa = { .sa_handler = handler };
    sigemptyset(&sa.sa_mask);
    CHECK(!sigaction(SIGUSR1, &sa, NULL));
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(!kill(getpid(), SIGSTOP));
        struct timespec deadline = { .tv_sec = 2 };
        CHECK(syscall(SYS_futex, pair, 0, 0, &deadline, NULL, 0) == -1);
        CHECK(errno == EINTR && seen == 1);
        _exit(35);
    }
    int status;
    CHECK(waitpid(child, &status, WUNTRACED) == child);
    CHECK(WIFSTOPPED(status) && WSTOPSIG(status) == SIGSTOP);
    CHECK(!kill(child, SIGCONT));
    CHECK(waitpid(child, &status, WCONTINUED) == child && WIFCONTINUED(status));
    int moved = 0;
    for (int i = 0; i < 4096 && !moved; i++) {
        moved = syscall(SYS_futex, pair, 3, 0, 1, pair+1, 0);
        CHECK(moved == 0 || moved == 1);
        if (!moved) sched_yield();
    }
    CHECK(moved == 1 && !kill(child, SIGUSR1));
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 35);
    CHECK(syscall(SYS_futex, pair+1, 1, 1, NULL, NULL, 0) == 0);
    CHECK(!munmap(pair, 4096));
    puts("RESUME PASS stopped, continued, interrupted shared wait, child exit, no stale waiter");
    return 0;
}
