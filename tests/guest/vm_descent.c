// Private mappings and ordinary stack pages must not lose their original
// VPNs when a small dense owner array grows toward lower addresses.
#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/wait.h>
#include <stdlib.h>
#include <unistd.h>
#include <stdio.h>
#include <errno.h>

enum { P = 4096, N = 33 };
#define CHECK(x) do { if (!(x)) { \
    printf("DESCENT FAIL line=%d errno=%d\n", __LINE__,errno); exit(1); \
} } while (0)

__attribute__((noinline)) static int stack_pages(int depth) {
    volatile unsigned char page[P];
    page[0] = depth;
    page[P - 1] = depth + 1;
    if (depth && !stack_pages(depth - 1)) return 0;
    return page[0] == depth && page[P - 1] == depth + 1;
}

int main(void) {
    alarm(20);
    CHECK(stack_pages(21));
    volatile unsigned char *base = mmap(NULL, (N + 2) * P, PROT_NONE,
        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(base != MAP_FAILED);
    volatile unsigned char *p = base + P;
    CHECK(!mprotect((void *)p, N * P, PROT_READ | PROT_WRITE));
    for (int i = N - 1; i >= 0; --i) {
        p[i*P] = i + 1;
        CHECK(p[i*P + P - 1] == 0);
        p[i*P + P - 1] = N - i;
        for (int j = i; j < N; ++j)
            CHECK(p[j*P] == j + 1 && p[j*P + P - 1] == N - j);
    }
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        for (int i = N - 1; i >= 0; --i) p[i*P] += 1;
        for (int i = 0; i < N; ++i)
            CHECK(p[i*P] == i + 2 && p[i*P + P - 1] == N - i);
        _exit(23);
    }
    int status;
    CHECK(waitpid(child,&status,0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 23);
    for (int i = 0; i < N; ++i)
        CHECK(p[i*P] == i + 1 && p[i*P + P - 1] == N - i);
    int fd[2];
    CHECK(!pipe(fd));
    CHECK(write(fd[1], (void *)base, 1) == -1 && errno == EFAULT);
    CHECK(write(fd[1], (void *)(p + N*P), 1) == -1 && errno == EFAULT);
    CHECK(!close(fd[0]) && !close(fd[1]));
    CHECK(!munmap((void *)base, (N + 2)*P));
    puts("DESCENT PASS stack, 33 descending pages, guarded ends, child COW and wait");
    return 0;
}
