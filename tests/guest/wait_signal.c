#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>

#define CHECK(c) do { if (!(c)) { dprintf(1, "WAIT SIGNAL FAIL line %d errno %d\n", __LINE__, errno); _exit(1); } } while (0)
enum { WAIT = 0, WAKE = 1, REQUEUE = 3, WAIT_BITSET = 9, PRIVATE = 128 };
#define FX(p,op,val,n,q,mask) syscall(SYS_futex,(p),(op),(val),(long)(n),(q),(mask))

static _Atomic int word, moved, fired;
static int flags, wait_op, expect_errno;

static void handler(int signo) {
    if (signo != SIGUSR1) _exit(2);
    atomic_store(&word, 1);
    atomic_fetch_add(&fired, 1);
}

static void *worker(void *unused) {
    (void)unused;
    long rc = FX(&word, flags | wait_op, 0, 0, NULL, 4);
    CHECK(rc == -1 && errno == expect_errno);
    return NULL;
}

static void exercise(int private, int op, int restart) {
    struct sigaction sa = { .sa_handler = handler, .sa_flags = restart ? SA_RESTART : 0 };
    sigemptyset(&sa.sa_mask);
    CHECK(sigaction(SIGUSR1, &sa, NULL) == 0);
    flags = private;
    wait_op = op;
    expect_errno = restart ? EAGAIN : EINTR;
    atomic_store(&word, 0);
    atomic_store(&fired, 0);
    pthread_t t;
    CHECK(!pthread_create(&t, NULL, worker, NULL));
    // A successful move confirms that the worker is sleeping. The
    // signal handler changes the original word so a restart gets EAGAIN.
    for (;;) {
        long rc = FX(&word, REQUEUE | flags, 0, 1, &moved, 0);
        if (rc == 1) break;
        CHECK(!rc);
        sched_yield();
    }
    CHECK(!pthread_kill(t, SIGUSR1));
    CHECK(!pthread_join(t, NULL));
    CHECK(atomic_load(&fired) == 1);
    CHECK(!FX(&moved, WAKE | flags, 1, 0, NULL, 0));
    CHECK(!FX(&word, WAKE | flags, 1, 0, NULL, 0));
}

int main(void) {
    alarm(15);
    CHECK(FX(&word, WAIT, 1, 0, NULL, 0) == -1 && errno == EAGAIN);
    CHECK(FX(&word, WAIT_BITSET, 0, 0, NULL, 0) == -1 && errno == EINVAL);
    CHECK(FX((char *)&word + 1, WAIT | PRIVATE, 0, 0, NULL, 0) == -1 && errno == EINVAL);
    for (int p = 0; p < 2; p++)
        for (int b = 0; b < 2; b++)
            for (int restart = 0; restart < 2; restart++)
                exercise(p ? PRIVATE : 0, b ? WAIT_BITSET : WAIT, restart);
    puts("WAIT SIGNAL PASS private/shared, wait/bitset, requeue, EINTR, SA_RESTART, errors");
}
