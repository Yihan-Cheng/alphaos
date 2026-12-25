#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

enum { P = 4096, RW = PROT_READ | PROT_WRITE, N = 144 };
#define CHECK(c) do { if (!(c)) { dprintf(1, "VM_FAST FAIL line=%d errno=%d\n", __LINE__, errno); _exit(1); } } while (0)

static unsigned char *blank(size_t bytes) {
    unsigned char *p = mmap(NULL, bytes, RW, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(p != MAP_FAILED);
    return p;
}

int main(void) {
    unsigned char *buf[N];
    alarm(20);
    for (int round = 0; round < 2; ++round) {
        for (int i = 0; i < N; ++i) {
            buf[i] = blank((i % 16 + 1) * P);
            buf[i][0] = i + 1;
            CHECK(buf[i][P - 1] == 0);
            buf[i][P - 1] = 177;
        }
        // Remapping a sparse range must not inherit an unrelated first
        // page. Copy-on-write and untouched pages survive the move.
        unsigned char *src = blank(9 * P);
        src[P] = 82; src[7 * P] = 123;
        CHECK(!madvise(src, P, MADV_DONTNEED));
        unsigned char *to = blank(14 * P);
        CHECK(!munmap(to, 14 * P));
        pid_t child = fork();
        CHECK(child >= 0);
        if (!child) {
            CHECK(mremap(src, 9 * P, 14 * P, MREMAP_MAYMOVE | MREMAP_FIXED, to) == to);
            CHECK(!to[0] && to[P] == 82 && to[7 * P] == 123 && !to[13 * P]);
            to[P] = 77;
            for (int i = 0; i < N; ++i) {
                CHECK(buf[i][0] == i + 1);
                buf[i][0] = 201;
                CHECK(!madvise(buf[i], P, MADV_DONTNEED));
                CHECK(!buf[i][0] && !buf[i][P - 1]);
            }
            _exit(0);
        }
        int status;
        CHECK(waitpid(child, &status, 0) == child && !status);
        CHECK(src[P] == 82 && src[7 * P] == 123);
        CHECK(!munmap(src, 9 * P));
        for (int j = 0; j < N; ++j) {
            int i = (j * 37) % N;
            CHECK(buf[i][0] == i + 1 && buf[i][P - 1] == 177);
            CHECK(!munmap(buf[i], (i % 16 + 1) * P));
        }
    }
    puts("VM_FAST PASS 288 private mappings, fork COW, discard, sparse relocation and reuse");
    return 0;
}
