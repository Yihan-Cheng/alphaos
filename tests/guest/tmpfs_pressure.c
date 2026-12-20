#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/xattr.h>
#include <unistd.h>

// Keep the namespace live until the last create. Dropping each file
// immediately would miss the peak during the remove phase of lat_fs.
static void path_for(char *path, int i) {
    snprintf(path, 64, "/var/tmp/pressure-%d/f%d", i / 100, i % 100);
}

int main(void) {
    enum { target = 320000 };
    char path[64], buf[8];
    int created = 0, result = 0;
    for (int i = 0; i < target; ++i) {
        if (i % 100 == 0) {
            snprintf(path, sizeof path, "/var/tmp/pressure-%d", i / 100);
            if (mkdir(path, 0700)) { result = 1; break; }
        }
        path_for(path, i);
        int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
        if (fd < 0) { result = 2; break; }
        ++created;
        if (i % 10000 == 0 && (write(fd, "data", 4) != 4 ||
            fsetxattr(fd, "user.test", "tag", 3, 0))) result = 3;
        if (close(fd)) result = 4;
        if (result) break;
    }
    printf("PRESSURE created=%d goal=%d status=%d errno=%d\n", created, target, result, errno);
    for (int i = created - 1; i >= 0; --i) {
        path_for(path, i);
        if (i % 10000 == 0) {
            int fd = open(path, O_RDONLY);
            if (fd < 0 || read(fd, buf, 4) != 4 || memcmp(buf, "data", 4) ||
                fgetxattr(fd, "user.test", buf, sizeof buf) != 3 || memcmp(buf, "tag", 3))
                result = 5;
            if (fd >= 0) close(fd);
        }
        if (unlink(path)) return 6;
        if (i % 100 == 0) {
            snprintf(path, sizeof path, "/var/tmp/pressure-%d", i / 100);
            if (rmdir(path)) return 7;
        }
    }
    path_for(path, 0);
    if (symlink("target", "/var/tmp/check-link") ||
        readlink("/var/tmp/check-link", buf, sizeof buf) != 6 || memcmp(buf, "target", 6) ||
        unlink("/var/tmp/check-link")) return 8;
    printf("PRESSURE removed=%d status=%d\n", created, result);
    return result;
}
