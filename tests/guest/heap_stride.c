#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

enum { PAGE = 4096, N = 240, RW = PROT_READ | PROT_WRITE };
static unsigned offsets[N];
#define CHECK(c) do { if (!(c)) { dprintf(1, "HEAP STRIDE FAIL line=%d errno=%d\n", __LINE__, errno); _exit(1); } } while (0)
static void fault(int sig) { _exit(sig == SIGSEGV ? 68 : 69); }

int main(void) {
    alarm(20);
    // Use the raw break in an isolated child. No libc heap allocation
    // between changing the break and putting it back.
    pid_t worker = fork();
    CHECK(worker >= 0);
    if (!worker) {
        uintptr_t orig = syscall(SYS_brk, 0);
        uintptr_t base = (orig + PAGE - 1) & ~(uintptr_t)(PAGE - 1);
        volatile unsigned char *p = (void *)base;
        unsigned steps[] = {3, 7, 5, 11};
        unsigned count = 0;
        for (int i = 0; i < N; ++i) {
            if (!(i % 4)) {
                count += 26;
                uintptr_t top = base + count * PAGE;
                CHECK(syscall(SYS_brk, top) == top);
                p[count * PAGE - 12] = 19;
            }
            unsigned pos = (i ? offsets[i - 1] : 0) + steps[i % 4];
            offsets[i] = pos;
            p[(pos - 1) * PAGE + 13] = (unsigned char)(i + 1);
        }
        for (int i = 0; i < N; ++i) {
            unsigned off = (offsets[i] - 1) * PAGE;
            CHECK(p[off + 13] == i + 1 && !p[off] && !p[off - PAGE]);
        }
        // Protection splits the heap at an interior page. A private write
        // and a discard across a hardware leaf must not affect the parent.
        unsigned guard = offsets[N / 2] - 1;
        CHECK(!mprotect((void *)(p + guard * PAGE), PAGE, PROT_READ));
        pid_t child = fork();
        CHECK(child >= 0);
        if (!child) {
            p[2 * PAGE + 13] = 211;
            CHECK(!madvise((void *)(p + 475 * PAGE), 89 * PAGE, MADV_DONTNEED));
            for (unsigned i = 475; i < 564; ++i)
                CHECK(!p[i * PAGE + 13] && !p[(i + 1) * PAGE - 12]);
            CHECK(signal(SIGSEGV, fault) != SIG_ERR);
            p[guard * PAGE + 13] = 0;
            _exit(42);
        }
        int status;
        CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 68);
        CHECK(!mprotect((void *)(p + guard * PAGE), PAGE, RW));
        for (int i = 0; i < N; ++i) CHECK(p[(offsets[i] - 1) * PAGE + 13] == i + 1);
        uintptr_t shorter = base + 1031 * PAGE;
        CHECK(syscall(SYS_brk, shorter) == shorter);
        CHECK(syscall(SYS_brk, base + count * PAGE) == base + count * PAGE);
        for (int i = 0; i < N; ++i)
            CHECK(p[(offsets[i] - 1) * PAGE + 13] == (offsets[i] <= 1031 ? i + 1 : 0));
        CHECK(syscall(SYS_brk, orig) == orig);
        // Crossing the old guard must discard *all* three heap segments.
        CHECK(syscall(SYS_brk, base + count * PAGE) == base + count * PAGE);
        for (int i = 0; i < N; ++i) CHECK(!p[(offsets[i] - 1) * PAGE + 13]);
        CHECK(syscall(SYS_brk, orig) == orig);
        _exit(0);
    }
    int status;
    CHECK(waitpid(worker, &status, 0) == worker && !status);
    puts("HEAP STRIDE PASS 240 sparse writes, fork, read-only guard, discard, shrink and zero on regrow");
}
