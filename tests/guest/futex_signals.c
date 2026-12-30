// Exercise signal delivery with an actual queued FUTEX_WAIT, independent
// of the relative speed of the two threads. Requeue witnesses registration.
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define CHECK(cond) do { if (!(cond)) { \
    printf("WAIT FAIL line=%d errno=%d\n", __LINE__, errno); \
    exit(1); } } while (0)
enum { WAIT_PRIVATE = 128, WAKE_PRIVATE = 129, REQUEUE_PRIVATE = 131 };
static int src, dst;
static atomic_int tid;
static volatile sig_atomic_t seen;
static sigset_t mask;

static void handler(int signo) {
    if (signo == SIGUSR1) ++seen;
}

static void *waiter(void *arg) {
    int blocked = *(int *)arg;
    CHECK(!pthread_sigmask(blocked ? SIG_BLOCK : SIG_UNBLOCK, &mask, NULL));
    atomic_store(&tid, syscall(SYS_gettid));
    long result = syscall(SYS_futex, &src, WAIT_PRIVATE, 0, NULL, NULL, 0);
    if (blocked) {
        CHECK(result == 0 && seen == 0);
        CHECK(!pthread_sigmask(SIG_UNBLOCK, &mask, NULL));
    } else {
        CHECK(result == -1 && errno == EINTR);
    }
    CHECK(seen == 1);
    return NULL;
}

int main(void) {
    struct sigaction action = { .sa_handler = handler };
    sigemptyset(&action.sa_mask);
    sigemptyset(&mask);
    sigaddset(&mask, SIGUSR1);
    CHECK(!sigaction(SIGUSR1, &action, NULL));
    alarm(10);
    CHECK(!pthread_sigmask(SIG_BLOCK, &mask, NULL));
    CHECK(!raise(SIGUSR1));
    struct timespec timeout = { .tv_nsec = 3000000 };
    CHECK(syscall(SYS_futex, &src, WAIT_PRIVATE, 0, &timeout, NULL, 0) == -1
          && errno == ETIMEDOUT && seen == 0);
    CHECK(!pthread_sigmask(SIG_UNBLOCK, &mask, NULL) && seen == 1);
    for (int blocked = 0; blocked < 2; ++blocked) {
        pthread_t thread;
        seen = 0;
        atomic_store(&tid, 0);
        CHECK(!pthread_create(&thread, NULL, waiter, &blocked));
        while (!atomic_load(&tid)) sched_yield();
        long moved;
        while (!(moved = syscall(SYS_futex, &src, REQUEUE_PRIVATE, 0, 1, &dst, 0)))
            sched_yield();
        CHECK(moved == 1);
        CHECK(!syscall(SYS_tgkill, getpid(), atomic_load(&tid), SIGUSR1));
        if (blocked) CHECK(syscall(SYS_futex, &dst, WAKE_PRIVATE, 1, NULL, NULL, 0) == 1);
        CHECK(!pthread_join(thread, NULL));
        CHECK(syscall(SYS_futex, &src, WAKE_PRIVATE, 1, NULL, NULL, 0) == 0);
        CHECK(syscall(SYS_futex, &dst, WAKE_PRIVATE, 1, NULL, NULL, 0) == 0);
    }
    alarm(0);
    puts("WAIT PASS pending masked timeout, interrupted wait, masked wake, no stale waiter");
    return 0;
}
