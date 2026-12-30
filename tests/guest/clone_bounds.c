// AlphaOS guest regression for the versioned clone3 input buffer.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef SYS_clone3
#define SYS_clone3 435
#endif
#define CHECK(c) do { if (!(c)) { \
    printf("CLONE BOUNDS FAIL line=%d errno=%d\n", __LINE__, errno); return 1; \
} } while (0)

static int spawn(unsigned char *args, size_t len, int expected) {
    long pid = syscall(SYS_clone3, args, len);
    if (pid == 0) _exit(37);
    if (pid < 0) return expected && errno == expected;
    int status;
    return waitpid(pid, &status, 0) == pid && !expected
        && WIFEXITED(status) && WEXITSTATUS(status) == 37;
}

static void caught(int signo) { (void)signo; }

static int signal_state(void (*expected)(int)) {
    struct sigaction a = {0}, b = {0};
    sigset_t mask;
    return sigaction(SIGUSR1, NULL, &a) == 0 && a.sa_handler == expected
        && sigaction(SIGUSR2, NULL, &b) == 0 && b.sa_handler == SIG_IGN
        && sigprocmask(SIG_BLOCK, NULL, &mask) == 0 && sigismember(&mask, SIGUSR1) == 1;
}

int main(void) {
    unsigned char *p = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(p != MAP_FAILED);
    CHECK(!mprotect(p + 4096, 4096, PROT_NONE));
    const size_t lengths[] = {64, 80, 88, 96};
    for (size_t i = 0; i < sizeof(lengths)/sizeof(lengths[0]); ++i) {
        size_t n = lengths[i];
        unsigned char *args = p + 4096 - n;
        memset(args, 0, n);
        args[32] = SIGCHLD;
        CHECK(spawn(args, n, 0));
        CHECK(spawn(args, n + 1, EFAULT));
    }
    unsigned char *args = p + 1;
    memset(args, 0, 96);
    args[32] = SIGCHLD;
    CHECK(spawn(args, 64, 0));
    CHECK(spawn(args, 63, EINVAL));
    args[88] = 1;
    CHECK(spawn(args, 89, E2BIG));
    // No invalid request should publish a child or touch the pidfd.
    uint64_t call[11] = {0};
    unsigned char *raw = (unsigned char *)call;
    call[0] = CLONE_SIGHAND;
    CHECK(spawn(raw, 64, EINVAL));
    call[0] = CLONE_THREAD | CLONE_VM;
    CHECK(spawn(raw, 64, EINVAL));
    call[0] = CLONE_FS | CLONE_NEWNS;
    CHECK(spawn(raw, 64, EINVAL));
    call[0] = 0;
    call[4] = 256;
    CHECK(spawn(raw, 64, EINVAL));
    call[4] = SIGCHLD;
    call[5] = (uintptr_t)p;
    CHECK(spawn(raw, 64, EINVAL));
    call[5] = 0;
    call[6] = 16;
    CHECK(spawn(raw, 64, EINVAL));
    call[6] = 0;
    call[0] = 0x1000; // CLONE_PIDFD
    call[1] = (uintptr_t)(p + 4096);
    CHECK(spawn(raw, 64, EFAULT));
    int result = 73;
    call[1] = (uintptr_t)&result;
    CHECK(spawn(raw, 64, EOPNOTSUPP) && result == 73);
    call[0] = 0;
    call[9] = 1;
    CHECK(spawn(raw, 80, EOPNOTSUPP));
    CHECK(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
    puts("CLONE FLAGS PASS invalid flags, pidfd, signal, stack and no leftover child");
    const uint64_t clear = UINT64_C(1) << 32;
    memset(call, 0, sizeof(call));
    call[0] = clear | CLONE_VM | CLONE_SIGHAND;
    CHECK(spawn(raw, 88, EINVAL));
    call[0] = UINT64_C(1) << 59;
    CHECK(spawn(raw, 88, EINVAL));
    struct sigaction action = { .sa_handler = caught };
    sigemptyset(&action.sa_mask);
    CHECK(!sigaction(SIGUSR1, &action, NULL));
    action.sa_handler = SIG_IGN;
    CHECK(!sigaction(SIGUSR2, &action, NULL));
    sigset_t blocked;
    sigemptyset(&blocked);
    sigaddset(&blocked, SIGUSR1);
    CHECK(!sigprocmask(SIG_BLOCK, &blocked, NULL));
    CHECK(signal_state(caught));
    for (int i = 0; i < 2; ++i) {
        call[0] = i ? clear : 0;
        call[4] = SIGCHLD;
        long pid = syscall(SYS_clone3, raw, 88);
        if (pid == 0) _exit(signal_state(i ? SIG_DFL : caught) ? 38 : 39);
        int status;
        CHECK(pid > 0 && waitpid(pid, &status, 0) == pid);
        CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 38);
        CHECK(signal_state(caught));
    }
    puts("CLONE CLEAR PASS child default, ignored preserved, blocked preserved, parent unchanged");
    CHECK(!munmap(p, 8192));
    puts("CLONE BOUNDS PASS 5 children exit=37, exact spans and invalid extensions");
    return 0;
}
