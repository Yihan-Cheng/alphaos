#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { \
    dprintf(1, "CLONE FAIL line %d errno=%d\n", __LINE__, errno); _exit(1); \
} } while (0)

static long clone_tid(unsigned long flags, void *ptid, void *ctid) {
    // Raw fork-style clone uses a private copy of this stack.
#if defined(__riscv)
    return syscall(SYS_clone, flags | SIGCHLD, 0L, ptid, 0L, ctid);
#elif defined(__loongarch__)
    return syscall(SYS_clone, flags | SIGCHLD, 0L, ptid, ctid, 0L);
#else
#error unexpected clone ABI
#endif
}

static volatile int parent_out = -41, child_out = -42;
static _Atomic int worker_tid, release_worker;
static volatile int clear_tid;

static void *worker(void *unused) {
    worker_tid = syscall(SYS_gettid);
    while (!release_worker) sched_yield();
    return unused;
}

static void check_rejected_exec(void) {
    pthread_t thread;
    int me = syscall(SYS_gettid);
    clear_tid = me;
    CHECK(syscall(SYS_set_tid_address, &clear_tid) == me);
    CHECK(!pthread_create(&thread, NULL, worker, NULL));
    while (!worker_tid) sched_yield();
    int other = worker_tid;
    CHECK(!syscall(SYS_tgkill, me, other, 0));
    char *args[] = {"busybox", "false", NULL};
    char *env[] = {NULL};
    CHECK(execve("/musl/busybox", args, env) == -1 && errno == EAGAIN);
    CHECK(clear_tid == me && syscall(SYS_gettid) == me);
    CHECK(!syscall(SYS_tkill, other, 0) && !syscall(SYS_tgkill, me, other, 0));
    release_worker = 1;
    CHECK(!pthread_join(thread, NULL));
    // Once the sibling exits, real exec must work again.
    args[1] = "true";
    execve("/musl/busybox", args, env);
    _exit(7);
}

int main(void) {
    alarm(20);
    void *bad = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(bad != MAP_FAILED);
    const unsigned long both = CLONE_PARENT_SETTID | CLONE_CHILD_SETTID;
    for (int i = 0; i < 24; ++i) {
        CHECK(clone_tid(CLONE_PARENT_SETTID, bad, NULL) == -1 && errno == EFAULT);
        CHECK(clone_tid(both, (void *)&parent_out, bad) == -1 && errno == EFAULT);
        CHECK(parent_out == -41);
        CHECK(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
    }
    // Check the original integer, before any virtual-address masking.
    void *high = (void *)((unsigned long)&parent_out | (1UL << 63));
    CHECK(clone_tid(CLONE_PARENT_SETTID, high, NULL) == -1 && errno == EFAULT);
    CHECK(parent_out == -41 && waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
    CHECK(!munmap(bad, 4096));
    for (int i = 0; i < 16; ++i) {
        parent_out = -41;
        pid_t pid = clone_tid(both, (void *)&parent_out, (void *)&child_out);
        CHECK(pid >= 0);
        if (!pid) {
            CHECK(child_out == syscall(SYS_gettid) && parent_out == -41);
            _exit(17);
        }
        CHECK(parent_out == pid && child_out == -42);
        int status;
        CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 17);
    }
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        alarm(10);
        check_rejected_exec();
        _exit(8);
    }
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && !WEXITSTATUS(status));
    puts("CLONE PASS 49 failed copyouts, 16 private TID pairs, busy exec preserved both TIDs, retry succeeded");
    return 0;
}
