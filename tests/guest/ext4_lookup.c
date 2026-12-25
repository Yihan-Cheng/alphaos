#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#define A "/musl/lookup-a"
#define B "/musl/lookup-b"
#define LONG_NAME A "/abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456789"
#define CHECK(x) do { if (!(x)) { \
    printf("EXT4 LOOKUP FAIL line %d errno=%d %s\n", __LINE__, errno, #x); \
    exit(1); } } while (0)

static void missing(const char *path) {
    for (int i = 0; i < 3; ++i) {
        errno = 0;
        CHECK(open(path, O_RDONLY) == -1 && errno == ENOENT);
    }
}

static void expect(const char *path, char value) {
    char buf[2];
    int fd = open(path, O_RDONLY);
    CHECK(fd >= 0 && read(fd, buf, sizeof buf) == 1 && buf[0] == value);
    CHECK(close(fd) == 0);
}

static void create(const char *path, char value) {
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0600);
    CHECK(fd >= 0 && write(fd, &value, 1) == 1 && close(fd) == 0);
    expect(path, value);
}

int main(void) {
    missing(A);
    CHECK(mkdir(A, 0700) == 0 && mkdir(B, 0700) == 0);
    missing(A "/item");
    create(A "/item", 'a');
    missing(A "/items");
    missing(B "/item");
    expect(A "/item", 'a');
    create(B "/item", 'b');
    expect(A "/item", 'a');
    missing(A "/items");

    missing(B "/moved");
    CHECK(syscall(SYS_renameat2, AT_FDCWD, A "/item", AT_FDCWD, B "/moved", 0) == 0);
    missing(A "/item");
    expect(B "/moved", 'a');
    create(A "/item", 'c');
    expect(B "/moved", 'a');

    missing(A "/hard");
    CHECK(link(B "/item", A "/hard") == 0);
    expect(A "/hard", 'b');
    missing(A "/sym");
    CHECK(symlink(B "/item", A "/sym") == 0);
    char target[64];
    memset(target, 0x5a, sizeof target);
    CHECK(readlink(A "/sym", target, sizeof target) == sizeof(B "/item") - 1);
    CHECK(!memcmp(target, B "/item", sizeof(B "/item") - 1));
    CHECK(target[sizeof(B "/item") - 1] == 0x5a);
    memset(target, 0x5a, sizeof target);
    CHECK(readlink(A "/sym", target, 3) == 3);
    CHECK(!memcmp(target, B "/item", 3) && target[3] == 0x5a);
    CHECK(readlink(A "/item", target, sizeof target) == -1 && errno == EINVAL);
    expect(A "/sym", 'b');

    // Exceed 32 entries without intervening namespace changes.
    char path[64];
    for (int i = 0; i < 80; ++i) {
        snprintf(path, sizeof path, A "/absent-%02d", i);
        missing(path);
    }
    missing(A "/absent-00");
    missing(A "/absent-79");
    create(A "/absent-00", '0');
    missing(A "/absent-79");
    CHECK(unlink(A "/absent-00") == 0);
    missing(A "/absent-00");
    create(A "/absent-00", '1');

    missing(LONG_NAME "a");
    create(LONG_NAME "a", 'l');
    missing(LONG_NAME "b");
    expect(LONG_NAME "a", 'l');
    create(LONG_NAME "b", 'r');
    expect(LONG_NAME "a", 'l');

    CHECK(!unlink(LONG_NAME "a") && !unlink(LONG_NAME "b"));
    CHECK(!unlink(A "/absent-00") && !unlink(A "/sym") && !unlink(A "/hard"));
    CHECK(!unlink(A "/item") && !unlink(B "/item") && !unlink(B "/moved"));
    CHECK(!rmdir(A) && !rmdir(B));
    puts("EXT4 LOOKUP PASS repeated misses, create, rename, links, 80 names and long prefixes");
    return 0;
}
