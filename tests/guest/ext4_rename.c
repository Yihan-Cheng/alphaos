#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

/* Run only as /init on the disposable fixture built by check_ext4_rename.py. */
static int checks, failures;
static int check(int ok, const char *name) {
    printf("CHECK %s %s\n", ok ? "PASS" : "FAIL", name);
    checks++;
    failures += !ok;
    return ok;
}
static int match(int fd, const void *want, size_t size) {
    char buf[32];
    return size <= sizeof(buf) && pread(fd, buf, size, 0) == (ssize_t)size
        && memcmp(buf, want, size) == 0;
}
static int path_match(const char *path, const void *want, size_t size) {
    int fd = open(path, O_RDONLY);
    int ok = fd >= 0 && match(fd, want, size);
    if (fd >= 0) close(fd);
    return ok;
}
static int create(const char *path, const char *data) {
    int fd = open(path, O_CREAT|O_TRUNC|O_RDWR, 0600);
    if (fd < 0) return -1;
    if (write(fd, data, strlen(data)) != (ssize_t)strlen(data) || fsync(fd) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}
static int rename_flags(const char *from, const char *to, unsigned flags) {
    return syscall(SYS_renameat2, AT_FDCWD, from, AT_FDCWD, to, flags);
}
static void open_source(void) {
    int fd = create("/source", "alpha");
    if (!check(fd >= 0, "source-open-write-sync")) return;
    int copy = dup(fd);
    check(copy >= 0, "source-dup");
    int moved = rename("/source", "/renamed") == 0;
    check(moved, "source-rename");
    struct stat st;
    int live = moved && fstat(fd, &st) == 0;
    check(live && st.st_size == 5, "old-fd-fstat");
    check(live && match(fd, "alpha", 5), "old-fd-pread");
    char buf[8] = {0};
    check(live && lseek(fd, 0, SEEK_SET) == 0 && read(fd, buf, 5) == 5
          && memcmp(buf, "alpha", 5) == 0, "old-fd-read");
    check(live && lseek(fd, 0, SEEK_SET) == 0 && write(fd, "A", 1) == 1, "old-fd-write");
    check(live && pwrite(fd, "XYZ", 3, 1) == 3, "old-fd-pwrite");
    check(live && ftruncate(fd, 6) == 0, "old-fd-ftruncate");
    check(live && fsync(fd) == 0, "old-fd-fsync");
    const char expected[6] = {'A','X','Y','Z','a',0};
    check(live && copy >= 0 && match(copy, expected, 6), "dup-fd-same-object");
    check(path_match("/renamed", expected, 6), "new-path-same-object");
    int replacement = create("/source", "other");
    check(replacement >= 0, "old-path-recreated");
    check(live && match(fd, expected, 6), "old-fd-isolated-from-recreated-path");
    check(path_match("/source", "other", 5), "recreated-path-content");
    if (replacement >= 0) close(replacement);
    if (copy >= 0) close(copy);
    close(fd);
}
static void no_op_and_flags(void) {
    int fd = create("/same", "same");
    if (!check(fd >= 0, "same-path-setup")) return;
    check(rename("/same", "/same") == 0, "same-path-rename");
    struct stat st;
    int live = fstat(fd, &st) == 0;
    check(live && match(fd, "same", 4) && path_match("/same", "same", 4), "same-path-preserved");
    close(fd);

    fd = create("/nr-source", "noreplace");
    if (!check(fd >= 0, "noreplace-setup")) return;
    close(fd);
    check(rename_flags("/nr-source", "/nr-dest", 1) == 0, "noreplace-missing-target");
    check(path_match("/nr-dest", "noreplace", 9), "noreplace-moved-data");
    fd = create("/nr-source", "keep");
    if (!check(fd >= 0, "noreplace-second-source")) return;
    close(fd);
    errno = 0;
    int rc = rename_flags("/nr-source", "/nr-dest", 1);
    check(rc == -1 && errno == EEXIST, "noreplace-existing-target-error");
    check(path_match("/nr-source", "keep", 4) && path_match("/nr-dest", "noreplace", 9), "noreplace-failure-preserves-both");

    fd = create("/flag-a", "left");
    int other = create("/flag-b", "right");
    if (!check(fd >= 0 && other >= 0, "flags-setup")) return;
    close(fd); close(other);
    check(rename_flags("/flag-a", "/flag-b", 2) == -1, "exchange-rejected");
    check(path_match("/flag-a", "left", 4) && path_match("/flag-b", "right", 5), "exchange-preserves-both");
    check(rename_flags("/flag-a", "/whiteout-new", 4) == -1, "whiteout-rejected");
    check(path_match("/flag-a", "left", 4), "whiteout-preserves-source");
    errno = 0;
    fd = open("/whiteout-new", O_RDONLY);
    check(fd < 0 && errno == ENOENT, "whiteout-target-absent");
    if (fd >= 0) close(fd);
}
static void replacement(void) {
    int source = create("/replace-src", "winner");
    int target = open("/replace-dst", O_CREAT|O_TRUNC|O_RDWR, 0600);
    if (!check(source >= 0 && target >= 0, "closed-target-setup")) return;
    check(write(target, "loser", 5) == 5 && close(target) == 0, "closed-target-dirty-cache");
    check(rename("/replace-src", "/replace-dst") == 0, "closed-target-replace");
    check(path_match("/replace-dst", "winner", 6), "closed-target-new-content");
    /* Source was fsynced by create before rename. Do not fsync it again here:
       that could hide an obsolete target inode flushing over the moved file. */
    close(source);

    source = create("/busy-src", "src");
    target = create("/busy-dst", "dst");
    if (!check(source >= 0 && target >= 0, "open-target-setup")) return;
    errno = 0;
    int rc = rename("/busy-src", "/busy-dst");
    check(rc == -1 && errno == EBUSY, "open-target-busy");
    check(path_match("/busy-src", "src", 3) && path_match("/busy-dst", "dst", 3), "open-target-paths-preserved");
    struct stat st;
    int source_live = fstat(source, &st) == 0;
    int target_live = fstat(target, &st) == 0;
    check(source_live && target_live && match(source, "src", 3) && match(target, "dst", 3), "open-target-fds-preserved");
    close(target);
    check(rename("/busy-src", "/busy-dst") == 0, "closed-target-retry");
    check(source_live && match(source, "src", 3), "closed-target-retry-source-fd");
    check(source_live && fsync(source) == 0, "closed-target-retry-fsync");
    check(path_match("/busy-dst", "src", 3), "closed-target-retry-content");
    close(source);
}
static void type_error(void) {
    int fd = create("/type-file", "typed");
    if (!check(fd >= 0 && mkdir("/type-dir", 0700) == 0, "type-error-setup")) return;
    errno = 0;
    int rc = rename("/type-file", "/type-dir");
    check(rc == -1 && errno == EISDIR, "file-over-dir-error");
    struct stat st;
    int live = fstat(fd, &st) == 0;
    check(live && match(fd, "typed", 5), "type-error-open-fd-preserved");
    check(path_match("/type-file", "typed", 5), "type-error-source-preserved");
    check(stat("/type-dir", &st) == 0 && S_ISDIR(st.st_mode), "type-error-directory-preserved");
    close(fd);
}
static void unlink_busy(void) {
    int fd = create("/unlink-busy", "retained");
    if (!check(fd >= 0, "unlink-open-setup")) return;
    errno = 0;
    int rc = unlink("/unlink-busy");
    check(rc == -1 && errno == EBUSY, "unlink-open-busy");
    check(path_match("/unlink-busy", "retained", 8), "unlink-busy-name-preserved");
    struct stat st;
    int live = fstat(fd, &st) == 0;
    check(live && match(fd, "retained", 8), "unlink-busy-fd-preserved");
    close(fd);
    check(unlink("/unlink-busy") == 0, "unlink-after-close");
    errno = 0;
    fd = open("/unlink-busy", O_RDONLY);
    check(fd < 0 && errno == ENOENT, "unlink-after-close-name-absent");
    if (fd >= 0) close(fd);
    fd = create("/unlink-busy", "fresh");
    check(fd >= 0 && match(fd, "fresh", 5), "unlink-recreated-content");
    if (fd >= 0) close(fd);
}
static void hardlink_same_inode(void) {
    int fd = create("/hard-old", "linked");
    if (!check(fd >= 0, "hardlink-setup")) return;
    close(fd);
    int linked = link("/hard-old", "/hard-new") == 0;
    check(linked, "hardlink-create");
    check(linked && rename("/hard-old", "/hard-new") == 0, "hardlink-rename-noop");
    check(linked && path_match("/hard-old", "linked", 6), "hardlink-old-name-preserved");
    check(linked && path_match("/hard-new", "linked", 6), "hardlink-new-name-preserved");
}
static void nonempty_directory(void) {
    int made = mkdir("/dir-from", 0700) == 0 && mkdir("/dir-to", 0700) == 0;
    int fd = made ? create("/dir-to/leaf", "leaf") : -1;
    if (!check(made && fd >= 0, "nonempty-directory-setup")) return;
    close(fd);
    check(rename("/dir-from", "/dir-to") == -1, "nonempty-directory-rejected");
    struct stat st;
    check(stat("/dir-from", &st) == 0 && S_ISDIR(st.st_mode), "nonempty-directory-source-preserved");
    check(stat("/dir-to", &st) == 0 && S_ISDIR(st.st_mode), "nonempty-directory-target-preserved");
    check(path_match("/dir-to/leaf", "leaf", 4), "nonempty-directory-child-preserved");
}
int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    open_source();
    no_op_and_flags();
    replacement();
    type_error();
    unlink_busy();
    hardlink_same_inode();
    nonempty_directory();
    printf("PROBE_END checks=%d failed=%d\n", checks, failures);
    if (getpid() == 1) reboot(RB_POWER_OFF);
    return failures != 0;
}
