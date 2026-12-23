#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <sys/uio.h>
#include <unistd.h>

static int checks;
static int failures;

static void check(int ok, const char *name) {
    checks++;
    if (!ok) {
        failures++;
        printf("FAIL %s errno=%d\n", name, errno);
    }
}

static void expect_bad_fd(ssize_t result, const char *name) {
    check(result == -1 && errno == EBADF, name);
}

static void read_attempts(int fd) {
    char data[4] = "???";
    struct iovec vec = {data, 3};
    errno = 0; expect_bad_fd(read(fd, data, 3), "read");
    errno = 0; expect_bad_fd(read(fd, data, 0), "read zero");
    errno = 0; expect_bad_fd(readv(fd, &vec, 1), "readv");
    errno = 0; expect_bad_fd(pread(fd, data, 3, 0), "pread");
    errno = 0; expect_bad_fd(preadv(fd, &vec, 1, 0), "preadv");
    check(memcmp(data, "???", 3) == 0, "rejected reads preserve buffer");
}

static void write_attempts(int fd) {
    char data[] = "xyz";
    struct iovec vec = {data, 3};
    errno = 0; expect_bad_fd(write(fd, data, 3), "write");
    errno = 0; expect_bad_fd(write(fd, data, 0), "write zero");
    errno = 0; expect_bad_fd(writev(fd, &vec, 1), "writev");
    errno = 0; expect_bad_fd(pwrite(fd, data, 3, 0), "pwrite");
    errno = 0; expect_bad_fd(pwritev(fd, &vec, 1, 0), "pwritev");
}

static void exercise(const char *path) {
    printf("FD_MODE_PATH %s\n", path);
    int rw = open(path, O_CREAT | O_RDWR | O_TRUNC, 0600);
    check(rw >= 0, "create file");
    if (rw < 0) return;
    check(write(rw, "abc", 3) == 3, "allowed write");
    int ro = open(path, O_RDONLY);
    int wo = open(path, O_WRONLY);
    check(ro >= 0 && wo >= 0, "open access modes");
    if (ro < 0 || wo < 0) goto done;
    read_attempts(wo);
    write_attempts(ro);
    int copy = dup(wo);
    check(copy >= 0, "dup write descriptor");
    check(fcntl(copy, F_SETFL, O_NONBLOCK | O_APPEND | O_RDWR) == 0, "fcntl status flags");
    read_attempts(copy);
    check((fcntl(copy, F_GETFL) & O_ACCMODE) == O_WRONLY, "fcntl preserves mode");
    check(lseek(ro, 0, SEEK_CUR) == 0, "readonly offset preserved");
    check(lseek(wo, 0, SEEK_CUR) == 0, "writeonly offset preserved");
    close(copy);
    int pathfd = open(path, O_PATH);
    check(pathfd >= 0, "open path descriptor");
    if (pathfd >= 0) {
        read_attempts(pathfd);
        write_attempts(pathfd);
        close(pathfd);
    }
    off_t pos = 0;
    errno = 0; expect_bad_fd(sendfile(ro, rw, &pos, 1), "sendfile readonly output");
    check(pos == 0, "sendfile rejected output preserves offset");
    errno = 0; expect_bad_fd(sendfile(rw, wo, &pos, 1), "sendfile writeonly input");
    check(pos == 0, "sendfile rejected input preserves offset");
    errno = 0; expect_bad_fd(copy_file_range(wo, &pos, rw, NULL, 1, 0), "copy writeonly input");
    errno = 0; expect_bad_fd(copy_file_range(rw, &pos, ro, NULL, 1, 0), "copy readonly output");
    char data[4] = {0};
    check(pread(ro, data, 3, 0) == 3 && !memcmp(data, "abc", 3), "allowed read and unchanged contents");
done:
    if (ro >= 0) close(ro);
    if (wo >= 0) close(wo);
    close(rw);
    unlink(path);
}

static void check_tmpfs_growth(int second_page) {
    const char *path = "/tmp/fd-growth";
    int fd = open(path, O_RDWR | O_TRUNC | O_CREAT, 0600);
    check(fd >= 0, "create small file");
    if (fd < 0) return;
    check(unlink(path) == 0, "retain unlinked fd");
    check(pwrite(fd, "A", 1, 37) == 1, "sparse first write");
    char data[38], empty[37] = {0};
    check(pread(fd, data, sizeof data, 0) == sizeof data &&
          !memcmp(data, empty, 37) && data[37] == 'A', "first page zero prefix");
    if (second_page) {
        check(pwrite(fd, "C", 1, 4099) == 1, "grow across page");
    } else {
        check(ftruncate(fd, 10) == 0 && ftruncate(fd, 38) == 0 &&
              pread(fd, data, 1, 37) == 1 && !data[0], "truncate clears tail");
        check(pwrite(fd, "A", 1, 37) == 1, "rewrite first page");
    }
    size_t len = second_page ? 4100 : 38;
    char *p = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    check(p != MAP_FAILED, "map small file");
    if (p != MAP_FAILED) {
        check(p[37] == 'A' && (!second_page || (p[4098] == 0 && p[4099] == 'C')),
              "mapping preserves bytes");
        p[37] = 'B';
        check(pread(fd, data, 1, 37) == 1 && data[0] == 'B', "mapping and fd share frame");
        munmap(p, len);
    }
    close(fd);
}

static void check_parent_lookup(void) {
    check(mkdir("/tmp/lookup-a", 0700) == 0, "create parent");
    int old = open("/tmp/lookup-a/x", O_CREAT | O_RDWR, 0600);
    check(old >= 0 && write(old, "Q", 1) == 1, "seed child");
    check(rename("/tmp/lookup-a", "/tmp/lookup-b") == 0, "rename parent");
    errno = 0;
    check(open("/tmp/lookup-a/x", O_RDONLY) == -1 && errno == ENOENT, "old path gone");
    check(mkdir("/tmp/lookup-a", 0700) == 0, "new parent with same name");
    int fresh = open("/tmp/lookup-a/x", O_CREAT | O_EXCL | O_RDWR, 0600);
    char c;
    check(fresh >= 0 && read(fresh, &c, 1) == 0 && pread(old, &c, 1, 0) == 1 && c == 'Q',
          "new and renamed parents distinct");
    close(old);
    close(fresh);
    check(unlink("/tmp/lookup-a/x") == 0 && rmdir("/tmp/lookup-a") == 0, "drop parent");
    check(unlink("/tmp/lookup-b/x") == 0 && rmdir("/tmp/lookup-b") == 0, "drop renamed parent");
}

int main(void) {
    alarm(20);
    check_parent_lookup();
    check_tmpfs_growth(0);
    check_tmpfs_growth(1);
    exercise("/tmp/fd-access-mode");
    exercise("/musl/fd-access-mode");
    printf("FD_ACCESS_RESULT checks=%d failures=%d\n", checks, failures);
    return failures != 0;
}
