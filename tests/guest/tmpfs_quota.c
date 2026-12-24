// A removed but still open file must keep its charge until the last close.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("QUOTA FAIL line %d errno %d\n", __LINE__, errno); return 1; } } while (0)
#define ROOT "/var/tmp/alpha-quota"

int main(void) {
    struct statfs fs;
    CHECK(!mkdir(ROOT, 0700));
    CHECK(!mount("tmpfs", ROOT, "tmpfs", 0, "size=4096"));
    int a = open(ROOT "/a", O_CREAT | O_RDWR | O_EXCL, 0600);
    int b = open(ROOT "/b", O_CREAT | O_RDWR | O_EXCL, 0600);
    CHECK(a >= 0 && b >= 0);
    CHECK(write(a, "A", 1) == 1 && !unlink(ROOT "/a"));
    CHECK(!fstatfs(b, &fs) && fs.f_blocks == 1 && fs.f_bfree == 0);
    CHECK(write(b, "B", 1) == -1 && errno == ENOSPC);
    char x = 0;
    CHECK(pread(a, &x, 1, 0) == 1 && x == 'A');
    CHECK(!close(a) && write(b, "B", 1) == 1);
    CHECK(!ftruncate(b, 0) && !fstatfs(b, &fs) && fs.f_bfree == 1);
    CHECK(pwrite(b, "C", 1, 4096) == 1);
    CHECK(pread(b, &x, 1, 4096) == 1 && x == 'C');
    CHECK(!close(b) && !unlink(ROOT "/b"));
    CHECK(!umount(ROOT) && !rmdir(ROOT));
    puts("QUOTA PASS held charge, ENOSPC, close, truncate and reuse");
    return 0;
}
