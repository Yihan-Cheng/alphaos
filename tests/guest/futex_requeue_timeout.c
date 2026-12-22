#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

enum { WAIT_PRIVATE = 128, WAKE_PRIVATE = 129, REQUEUE_PRIVATE = 131 };
static int source, middle, target;

static void *wait_for_timeout(void *unused)
{
    struct timespec limit = { .tv_nsec = 100000000 };
    int ret = syscall(SYS_futex, &source, WAIT_PRIVATE, 0, &limit, NULL, 0);
    return (void *)(long)(ret == -1 ? errno : 0);
}

int main(void)
{
    for (int i = 0; i < 5; i++) {
        pthread_t thread;
        assert(pthread_create(&thread, NULL, wait_for_timeout, NULL) == 0);
        int moved = 0;
        for (int j = 0; j < 10000 && !moved; j++) {
            sched_yield();
            moved = syscall(SYS_futex, &source, REQUEUE_PRIVATE, 0, 1, &middle, 0);
        }
        assert(moved == 1);
        assert(syscall(SYS_futex, &middle, REQUEUE_PRIVATE, 0, 1, &target, 0) == 1);
        void *result;
        assert(pthread_join(thread, &result) == 0);
        int stale = syscall(SYS_futex, &target, WAKE_PRIVATE, 1, NULL, NULL, 0);
        printf("FUTEX_REQUEUE errno=%ld stale=%d\n", (long)result, stale);
        assert((long)result == ETIMEDOUT && stale == 0);
    }
    puts("REQUEUE_PASS");
}
