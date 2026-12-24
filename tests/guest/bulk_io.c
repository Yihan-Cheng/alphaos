#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("BULK FAIL line %d errno %d\n", __LINE__, errno); return 1; } } while (0)
enum { len = 145 * 4096 + 113, nfiles = 137 };
static unsigned char src[len+64], dst[len+64];

int main(void)
{
    int fds[nfiles], high = 0;
    char path[120];
    fd_set set;
    FD_ZERO(&set);
    CHECK(!mkdir("/var/tmp/alpha-io", 0700));
    for (int i = 0; i < nfiles; i++) {
        snprintf(path, sizeof path, "/var/tmp/alpha-io/%d", i);
        int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
        CHECK(fd >= 0 && fd < FD_SETSIZE);
        fds[i] = fd;
        if (fd > high) high = fd;
        FD_SET(fd, &set);
    }
    struct timeval zero = {0};
    CHECK(select(high+1, NULL, &set, NULL, &zero) == nfiles);
    for (int i = 0; i < nfiles; i++) CHECK(FD_ISSET(fds[i], &set));
    CHECK(!close(high));
    CHECK(select(high+1, NULL, &set, NULL, &zero) == -1 && errno == EBADF);
    puts("BULK PASS multiword select");
    unsigned seed = 0xabc123u;
    for (size_t i = 0; i < sizeof src; i++) {
        seed = seed * 1664525u + 1013904223u;
        src[i] = seed >> 24;
    }
    int fd = fds[1];
    CHECK(fd != high && write(fd, src+3, len) == len);
    memset(dst, 0x9a, sizeof dst);
    CHECK(pread(fd, dst+13, len, 0) == len);
    CHECK(!memcmp(src+3, dst+13, len) && dst[12] == 0x9a && dst[len+13] == 0x9a);
    unsigned char *view = mmap(NULL, len, PROT_READ|PROT_WRITE, MAP_PRIVATE, fd, 0);
    CHECK(view != MAP_FAILED);
    view[100*4096] = 77;
    CHECK(!memcmp(view, src+3, 100*4096));
    CHECK(!memcmp(view+100*4096+1, src+3+100*4096+1, len-100*4096-1));
    CHECK(view[100*4096] == 77);
    CHECK(pread(fd,dst,len,0) == len && !memcmp(src+3,dst,len));
    CHECK(!munmap(view, len));
    puts("BULK PASS unaligned bytes, resident mmap and private COW");
    for (int i = 0; i < nfiles; i++) {
        snprintf(path, sizeof path, "/var/tmp/alpha-io/%d", i);
        CHECK(!unlink(path));
        if (fds[i] != high) {
            struct stat st;
            CHECK(!fstat(fds[i], &st) && st.st_nlink == 0);
            CHECK(!close(fds[i]));
        }
    }
    CHECK(!rmdir("/var/tmp/alpha-io"));
    puts("BULK PASS unlink and held handles");
    return 0;
}
