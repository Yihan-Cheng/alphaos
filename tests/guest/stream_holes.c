#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("HOLE FAIL line %d errno %d\n", __LINE__, errno); exit(1); } } while (0)
enum { P = 4096, N = 8*P, RW = PROT_READ|PROT_WRITE };

int main(void) {
    alarm(10);
    int fd[2];
    CHECK(!pipe(fd));
    unsigned char *p = mmap(NULL, 4*N, RW, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    CHECK(p != MAP_FAILED);
    unsigned char *dst = p + 2*N;
    memset(p, 0x11, 4*N);
    CHECK(fcntl(fd[0], F_SETFL, O_NONBLOCK) == 0);
    for (int i = 1; i < 8; i++) {
        memset(p+N, 0x20+i, N);
        // The first queued run must survive a later send that misses
        // after inspecting a nonempty prefix of an anonymous mapping.
        CHECK(write(fd[1], p, N) == N);
        CHECK(!madvise(p+N+i*P, P, MADV_DONTNEED));
        CHECK(write(fd[1], p+N, N) == N);
        memset(p+N, 0xff, N);
        CHECK(read(fd[0], dst, N) == N);
        CHECK(read(fd[0], dst+N, N) == N);
        for (int j = 0; j < N; j++) {
            CHECK(dst[j] == 0x11);
            CHECK(dst[N+j] == (j/P == i ? 0 : 0x20+i));
        }
        CHECK(read(fd[0], dst, 1) < 0 && errno == EAGAIN);
        // Rejoin populated ranges with a hole. Later writes must not
        // shift ownership or expose bytes from the discarded page.
        CHECK(!mprotect(p+N+P, 4*P, PROT_READ));
        CHECK(!mprotect(p+N+P, 4*P, RW));
        CHECK(!madvise(p+N+i*P, P, MADV_DONTNEED));
        CHECK(!mprotect(p+N+i*P, P, PROT_NONE));
        CHECK(!mprotect(p+N+i*P, P, RW));
        for (int j = 0; j < N; j++) CHECK(p[N+j] == (j/P == i ? 0 : 0xff));
    }
    CHECK(!close(fd[0]) && !close(fd[1]) && !munmap(p, 4*N));
    CHECK(!pipe2(fd, O_NONBLOCK|O_CLOEXEC));
    CHECK((fcntl(fd[0], F_GETFL) & (O_ACCMODE|O_NONBLOCK)) == O_NONBLOCK);
    CHECK((fcntl(fd[1], F_GETFL) & (O_ACCMODE|O_NONBLOCK)) == (O_WRONLY|O_NONBLOCK));
    CHECK((fcntl(fd[0], F_GETFD) & FD_CLOEXEC) && (fcntl(fd[1], F_GETFD) & FD_CLOEXEC));
    unsigned char full[2*N];
    memset(full, 0x54, sizeof full);
    CHECK(read(fd[0], full, 1) == -1 && errno == EAGAIN);
    CHECK(write(fd[1], full, sizeof full-1) == sizeof full-1);
    CHECK(write(fd[1], "XY", 2) == -1 && errno == EAGAIN);
    CHECK(write(fd[1], "A", 1) == 1);
    CHECK(write(fd[1], "B", 1) == -1 && errno == EAGAIN);
    CHECK(read(fd[0], full, sizeof full) == sizeof full);
    for (int i = 0; i < sizeof full-1; i++) CHECK(full[i] == 0x54);
    CHECK(full[sizeof full-1] == 'A');
    CHECK(!close(fd[1]) && read(fd[0], full, 1) == 0 && !close(fd[0]));
    puts("PIPE FLAGS PASS empty read, atomic full write, close and EOF");
    puts("HOLE PASS mixed queues, missing page 1..7, rejoin and empty tail");
}
