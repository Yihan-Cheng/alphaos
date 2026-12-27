#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("PRIVATE TAIL FAIL line %d errno %d\n", __LINE__, errno); exit(1); } } while (0)
enum { PAGE = 4096, N = 9 * PAGE };
static void check_bytes(const unsigned char *p, int from, int end, int expected) {
    for (int j = from; j < end; j++) CHECK(p[j] == expected);
}

int main(void) {
    alarm(10);
    struct sockaddr_in addr = { .sin_family = AF_INET, .sin_port = htons(39383),
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    int rx = socket(AF_INET, SOCK_DGRAM, 0), tx = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(rx >= 0 && tx >= 0 && !bind(rx, (void *)&addr, sizeof(addr)));
    CHECK(!connect(tx, (void *)&addr, sizeof(addr)));
    char file[] = "/var/tmp/tail-XXXXXX";
    int fd = mkstemp(file);
    CHECK(fd >= 0 && !unlink(file) && !ftruncate(fd, N));
    unsigned char *src = mmap(NULL, N, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    unsigned char *dst = mmap(NULL, N, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    unsigned char *shared = mmap(NULL, N, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    CHECK(src != MAP_FAILED && dst != MAP_FAILED && shared != MAP_FAILED);
    memset(shared, 0x35, N);
    memset(dst, 0x68, N);
    memset(src, 0x29, N);
    CHECK(send(tx, "W", 1, 0) == 1 && read(rx, dst, 1) == 1);
    const int lengths[] = {N-60, N-80, N-13, N-140, N-1000, N-1};
    for (int i = 0; i < 6; ++i) {
        src[0] = i + 1;
        CHECK(write(tx, src, lengths[i]) == lengths[i]);
    }
    memset(src, 0x47, N);
    memset(shared, 0x79, N);
    unsigned char suffix[PAGE];
    for (int i = 0; i < 6; ++i) {
        int len = lengths[i];
        if (i == 2) dst[N-75] = 0x55;  // Break a retained mapping before a longer receive.
        if (i == 4) {
            CHECK(!mprotect(dst + N-PAGE, PAGE, PROT_READ));
            CHECK(read(rx, dst, N) == -1 && errno == EFAULT);
            CHECK(!mprotect(dst + N-PAGE, PAGE, PROT_READ | PROT_WRITE));
        }
        memcpy(suffix, dst + len, N - len);
        CHECK(read(rx, dst, N) == len && dst[0] == i + 1);
        check_bytes(dst, 1, len, 0x29);
        CHECK(!memcmp(dst + len, suffix, N - len));
        check_bytes(shared, 0, N, 0x79);
        check_bytes(src, 0, N, 0x47);
    }
    CHECK(write(tx, src, N-40) == N-40 && write(tx, src, N-40) == N-40);
    CHECK(read(rx, dst, N) == N-40);
    CHECK(mmap(dst, N, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, fd, 0) == dst);
    memset(dst, 0x1b, N);
    CHECK(read(rx, dst, N) == N-40);
    check_bytes(dst, 0, N-40, 0x47);
    check_bytes(dst, N-40, N, 0x1b);
    CHECK(write(tx, src, N-55) == N-55 && read(rx, shared, N) == N-55);
    check_bytes(shared, 0, N-55, 0x47);
    check_bytes(shared, N-55, N, 0x79);
    CHECK(!munmap(shared, N) && !munmap(dst, N) && !munmap(src, N));
    CHECK(!close(rx) && !close(tx) && !close(fd));
    puts("PRIVATE TAIL PASS COW, mixed lengths, EFAULT, remap, shared alias and suffix");
    return 0;
}
