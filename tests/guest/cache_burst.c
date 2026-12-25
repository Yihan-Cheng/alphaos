// A hit may shorten the trap. It must still use the current description,
// VM protections, file length and direction, including after fd reuse.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { dprintf(1, "CACHE BURST FAIL line=%d errno=%d\n", __LINE__, errno); return 1; } } while (0)
enum { P = 4096, N = 2 * P };
static unsigned char source[N] __attribute__((aligned(P)));
static unsigned char result[N] __attribute__((aligned(P)));

int main(void) {
    const char *path = "/musl/short-cache.tmp";
    int fd = open(path, O_RDWR | O_CREAT | O_EXCL, 0600);
    CHECK(fd >= 0);
    int alias = dup(fd);
    CHECK(alias >= 0);
    for (int i = 0; i < N; i++) source[i] = (i * 71 + i / 131) & 255;
    CHECK(write(fd, source, N) == N);
    for (int i = 0; i < 64; i++) {
        off_t a = ((i * 3) % 8) * 1024;
        CHECK(lseek(fd, a, SEEK_SET) == a);
        source[a + 7] ^= i;
        CHECK(write(alias, source + a, 1024) == 1024);
        CHECK(pread(fd, result, 1024, a) == 1024 && !memcmp(result, source + a, 1024));
        CHECK(pwrite(alias, result, 1024, a) == 1024);
        CHECK(lseek(fd, 0, SEEK_CUR) == a + 1024);
        CHECK(lseek(alias, a, SEEK_SET) == a && read(fd, result, 1024) == 1024);
        CHECK(!memcmp(result, source + a, 1024));
    }
    // Preserve the shared description through a burst of identical
    // arguments, then replace the descriptor while a shortcut is armed.
    for (int i = 0; i < 512; i++) {
        off_t a = (i * 5 % 8) * 1024;
        CHECK(lseek(fd, a, SEEK_SET) == a && read(fd, result, 1024) == 1024);
        CHECK(!memcmp(result, source + a, 1024));
    }
    CHECK(lseek(alias, 0, SEEK_CUR) == 4096);
    int other = open("/musl/cache-alt.tmp", O_CREAT|O_EXCL|O_RDWR, 0600);
    CHECK(other >= 0 && write(other, source + 1024, 1024) == 1024);
    CHECK(lseek(other, 0, SEEK_SET) == 0 && pread(fd, result, 1024, 0) == 1024);
    CHECK(dup2(other, fd) == fd && read(fd, result, 1024) == 1024);
    CHECK(!memcmp(result, source + 1024, 1024) && lseek(other, 0, SEEK_CUR) == 1024);
    CHECK(dup2(alias, fd) == fd && close(other) == 0 && !unlink("/musl/cache-alt.tmp"));
    CHECK(pread(alias, result + P - 9, 64, P - 5) == 64);
    CHECK(!memcmp(result + P - 9, source + P - 5, 64));
    unsigned char *p = mmap(NULL, N, PROT_READ|PROT_WRITE, MAP_ANONYMOUS|MAP_PRIVATE, -1, 0);
    CHECK(p != MAP_FAILED);
    memset(p, 0x55, N);
    CHECK(!mprotect(p + P, P, PROT_NONE));
    CHECK(lseek(alias, 6, SEEK_SET) == 6 && read(fd, result, 1) == 1);
    CHECK(read(alias, p + P, 128) < 0 && errno == EFAULT);
    CHECK(lseek(fd, 0, SEEK_CUR) == 7);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(pread(fd, result, 1, 0) == 1);
        CHECK(read(fd, p, 1024) == 1024 && !memcmp(p, source + 7, 1024));
        _exit(0);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && !status);
    CHECK(lseek(alias, 0, SEEK_CUR) == 1031);
    for (int i = 0; i < P; i++) CHECK(p[i] == 0x55);
    CHECK(!munmap(p, N));
    // Different virtual addresses can select overlapping portions
    // of the very same cache page. Exercise both copy directions.
    unsigned char *shared = mmap(NULL, P, PROT_READ|PROT_WRITE, MAP_SHARED, fd, 0);
    CHECK(shared != MAP_FAILED);
    shared[0] ^= 0x55;
    source[0] ^= 0x55;
    for (int i = 0; i < 8; i++) {
        CHECK(pwrite(fd, shared, 2016, 23) == 2016);
        memmove(source + 23, source, 2016);
        CHECK(!memcmp(shared, source, P));
        CHECK(pread(alias, shared, 2016, 17) == 2016);
        memmove(source, source + 17, 2016);
        CHECK(!memcmp(shared, source, P));
    }
    CHECK(!munmap(shared, P));
    int ro = open(path, O_RDONLY);
    CHECK(ro >= 0 && pread(fd, result, 64, 0) == 64);
    CHECK(write(ro, source, 1) < 0 && errno == EBADF);
    CHECK(close(ro) == 0);
    int append = open(path, O_WRONLY | O_APPEND);
    CHECK(append >= 0 && lseek(append, 0, SEEK_SET) == 0);
    CHECK(pread(fd, result, 64, 0) == 64 && write(append, source, 11) == 11);
    CHECK(pread(fd, result, 32, N) == 11 && !memcmp(result, source, 11));
    CHECK(close(append) == 0 && ftruncate(alias, 1027) == 0);
    CHECK(pread(fd, result, 1024, 0) == 1024);
    CHECK(pread(fd, result, 64, 1024) == 3 && !memcmp(result, source + 1024, 3));
    CHECK(pread(fd, result, 64, 1027) == 0);
    CHECK(!close(alias) && !close(fd) && !unlink(path));
    puts("CACHE BURST PASS random seek, dup, positioned, protected, COW, overlapping aliases, append, EOF");
    return 0;
}
