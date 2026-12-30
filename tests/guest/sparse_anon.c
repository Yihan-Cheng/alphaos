// Private first writes to widely spaced allocation headers may train
// read-ahead. A skipped page, a prior occupant or a changed protection
// must never become a writable alias of a predicted page.
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

enum { P = 4096, COUNT = 14 };
#define CHECK(x) do { if (!(x)) { \
    printf("SPARSE FAIL line=%d errno=%d\n", __LINE__, errno); exit(1); \
} } while (0)

static void exercise(int n, int gap) {
    volatile unsigned char *area[COUNT];
    int fd[2];
    CHECK(pipe(fd) == 0);
    for (int i = 0; i < COUNT; ++i) {
        volatile unsigned char *p = mmap(NULL, n * P, PROT_READ | PROT_WRITE,
                                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        CHECK(p != MAP_FAILED);
        area[i] = p;
        // Write first, then check another byte so a read fault doesn't
        // hide the first-write path. Check both sides of the last page.
        for (int j = 0; j < n; j += gap) {
            p[j*P] = i + 1;
            CHECK(p[(j+1)*P - 1] == 0);
            p[(j+1)*P - 1] = 100 + i;
        }
    }
    volatile unsigned char *p = area[COUNT-1];
    int guard = 3 * gap;
    CHECK(mprotect((void *)(p + guard*P), P, PROT_NONE) == 0);
    CHECK(write(fd[1], (const void *)(p + guard*P), 1) == -1 && errno == EFAULT);
    CHECK(!mprotect((void *)(p + guard*P), P, PROT_READ | PROT_WRITE));
    CHECK(p[guard*P] == COUNT);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        for (int j = 0; j < n; ++j) {
            CHECK(p[P*j] == (j % gap ? 0 : COUNT));
            p[P*j] = 222;
        }
        _exit(41);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 41);
    for (int i = COUNT - 1; i >= 0; --i) {
        p = area[i];
        for (int j = 0; j < n; ++j) {
            CHECK(p[P*j] == (j % gap ? 0 : i + 1));
            CHECK(p[(j+1)*P-1] == (j % gap ? 0 : 100 + i));
        }
        CHECK(!munmap((void *)p, n * P));
    }
    CHECK(!close(fd[1]) && !close(fd[0]));
}

int main(void) {
    alarm(30);
    exercise(33, 5);
    exercise(131, 7);
    exercise(256, 13);
    exercise(257, 13);
    puts("SPARSE PASS 33/131/256/257 pages, zero gaps, guard, child COW and unmap");
    return 0;
}
