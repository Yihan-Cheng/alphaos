#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

int main(void)
{
    const char *name = "/var/tmp/alpha-mmap-probe";
    int fd = open(name, O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0);
    unsigned char block[4096];
    for (int i = 0; i < 32; ++i) {
        memset(block, i, sizeof(block));
        assert(write(fd, block, sizeof(block)) == sizeof(block));
    }
    size_t len = sizeof(block) * 32;
    unsigned char *a = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    unsigned char *b = mmap(NULL, len, PROT_READ, MAP_SHARED, fd, 0);
    unsigned char *c = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    assert(a != MAP_FAILED && b != MAP_FAILED && c != MAP_FAILED);
    for (int i = 0; i < 32; ++i)
        assert(a[i * 4096] == i && b[i * 4096] == i && c[i * 4096] == i);
    c[4096] = 64;
    a[4096] = 97;
    assert(msync(a, len, MS_SYNC) == 0);
    assert(msync(b, len, MS_INVALIDATE) == 0);
    assert(b[4096] == 97 && c[4096] == 64);
    assert(pread(fd, block, 1, 4096) == 1 && block[0] == 97);
    assert(msync(a + 1, len - 1, MS_SYNC) == -1 && errno == EINVAL);
    assert(msync(a, len, MS_SYNC | MS_ASYNC) == -1 && errno == EINVAL);
    assert(munmap(a, len) == 0 && munmap(b, len) == 0 && munmap(c, len) == 0);
    assert(msync(a, len, MS_SYNC) == -1 && errno == ENOMEM);
    assert(close(fd) == 0 && unlink(name) == 0);
    puts("Shared mmap, private COW, msync flags and gaps passed");
    return 0;
}
