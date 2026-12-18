// Private ext4 probe. Alternate duplicated descriptors over a 512 KiB file.
// Run on a disposable filesystem. Check EOF and sampled bytes outside timing.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/time.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { \
    printf("READ FAIL line=%d errno=%d\n", __LINE__, errno); return 1; \
} } while (0)

enum { BLOCK = 65536, LENGTH = 8 * BLOCK };
static unsigned char buf[BLOCK] __attribute__((aligned(4096)));

static unsigned char pattern(int pos) {
    return ((pos % BLOCK) * 17 + 7) % 251;
}

static long micros(void) {
    struct timeval t;
    gettimeofday(&t, NULL);
    return t.tv_sec * 1000000L + t.tv_usec;
}

int main(void) {
    int fd = open("/read-data", O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(fd >= 0);
    for (int i = 0; i < BLOCK; i++) buf[i] = pattern(i);
    for (int i = 0; i < LENGTH / BLOCK; i++)
        CHECK(write(fd, buf, BLOCK) == BLOCK);
    CHECK(!fsync(fd));
    int other = dup(fd);
    CHECK(other >= 0);

    const int sizes[] = {64, 1024, 4096, BLOCK};
    for (unsigned i = 0; i < sizeof sizes / sizeof sizes[0]; i++) {
        int n = sizes[i], count = n > 4096 ? 512 : 8192;
        CHECK(lseek(fd, 0, SEEK_SET) == 0);
        memset(buf, 0, sizeof buf);
        unsigned long sum = 0, expected = 0;
        long start = micros();
        for (int k = 0; k < count; k++) {
            if (k && (k * n) % LENGTH == 0)
                CHECK(lseek(fd, 0, SEEK_SET) == 0);
            CHECK(read(k % 2 ? other : fd, buf, n) == n);
            sum += buf[0] + buf[n - 1];
        }
        long elapsed = micros() - start;
        CHECK(lseek(other, 0, SEEK_CUR) == LENGTH);
        CHECK(read(fd, buf, 1) == 0);
        for (int k = 0; k < count; k++)
            expected += pattern(k * n) + pattern((k + 1) * n - 1);
        CHECK(sum == expected);
        printf("READ PASS bytes=%d count=%d us=%ld sum=%lu\n", n, count, elapsed, sum);
    }
    CHECK(!close(fd));
    CHECK(!close(other));
    CHECK(!unlink("/read-data"));
    return 0;
}
