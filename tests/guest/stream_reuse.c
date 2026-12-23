#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/select.h>
#include <time.h>
#include <unistd.h>

/* Run in an isolated writable ext4 directory. */
#define CHECK(expr) do { if (!(expr)) { \
    printf("FAIL line %d errno %d %s\n", __LINE__, errno, #expr); \
    return 1; \
} } while (0)

static int ready(int fd) {
    fd_set set;
    FD_ZERO(&set);
    FD_SET(fd, &set);
    struct timeval tv = {0};
    return select(fd + 1, &set, NULL, NULL, &tv);
}

static char buf[12300], src[12300];

int main(void) {
    const char *path = "stream-reuse.tmp";
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(fd >= 0);
    memset(src, 0xa5, sizeof src);
    CHECK(pwrite(fd, src, sizeof src, 5) == sizeof src);
    CHECK(pread(fd, buf, sizeof buf, 0) == sizeof buf);
    CHECK(!memcmp(buf, "\0\0\0\0\0", 5) && !memcmp(buf + 5, src, sizeof buf - 5));

    CHECK(ready(fd) == 1);
    int pp[2];
    CHECK(pipe(pp) == 0);
    CHECK(dup2(pp[0], fd) == fd);
    CHECK(ready(fd) == 0);
    CHECK(write(pp[1], "x", 1) == 1);
    CHECK(ready(fd) == 1);
    CHECK(read(fd, buf, 1) == 1 && buf[0] == 'x');
    CHECK(close(fd) == 0);
    CHECK(ready(fd) == -1 && errno == EBADF);
    close(pp[0]);
    close(pp[1]);
    puts("PROBE PASS select and pipe reuse");

    fd = open(path, O_RDWR);
    CHECK(fd >= 0);
    CHECK(ftruncate(fd, 4099) == 0);
    CHECK(ftruncate(fd, 8200) == 0);
    CHECK(pread(fd, buf, 4101, 4099) == 4101);
    for (int i = 0; i < 4101; i++) CHECK(buf[i] == 0);
    CHECK(pread(fd, buf, 1, 8200) == 0);
    puts("PROBE PASS partial truncate and regrow");

    CHECK(unlink(path) == 0);
    int next = open(path, O_CREAT | O_RDWR | O_EXCL, 0600);
    CHECK(next >= 0);
    CHECK(write(next, "new!", 4) == 4);
    CHECK(pwrite(fd, "old!", 4, 0) == 4);
    CHECK(pread(fd, buf, 4, 0) == 4 && !memcmp(buf, "old!", 4));
    close(fd);
    CHECK(pread(next, buf, 4, 0) == 4 && !memcmp(buf, "new!", 4));
    close(next);
    CHECK(unlink(path) == 0);
    puts("PROBE PASS unlink and recreate");

    struct timespec a, b;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &a) == 0);
    for (int j = 0; j < 64; j++) {
        struct timespec t = {0, 25000};
        CHECK(pselect(0, NULL, NULL, NULL, &t, NULL) == 0);
    }
    CHECK(clock_gettime(CLOCK_MONOTONIC, &b) == 0);
    long dt = (b.tv_sec - a.tv_sec) * 1000000000L + (b.tv_nsec - a.tv_nsec);
    CHECK(dt >= 1600000);
    printf("PROBE PASS short sleeps %ld ns\n", dt);
    return 0;
}
