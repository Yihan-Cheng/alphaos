#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void)
{
    const size_t page = 4096;
    const size_t len = 1024 * page;
    volatile unsigned char *p = mmap(NULL, len, PROT_READ | PROT_WRITE,
                                     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(p != MAP_FAILED);
    p[0] = 13;
    p[page] = 29;
    p[len - 1] = 71;
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        assert(madvise((void *)(p + page), len - 2 * page, MADV_DONTNEED) == 0);
        assert(p[0] == 13 && p[page] == 0 && p[len - 1] == 71);
        p[page] = 83;
        _exit(p[page] != 83);
    }
    int status;
    assert(waitpid(child, &status, 0) == child && status == 0);
    assert(p[page] == 29);
    assert(madvise((void *)(p + 1), page, MADV_DONTNEED) == -1 && errno == EINVAL);
    assert(madvise((void *)p, len, MADV_DONTNEED) == 0);
    assert(!p[0] && !p[page] && !p[len - 1]);
    assert(munmap((void *)p, len) == 0);
    assert(madvise((void *)p, page, MADV_DONTNEED) == -1 && errno == ENOMEM);

    // Reuse fragmented gaps without overwriting any live mappings.
    volatile unsigned char *blocks[256];
    for (int pass = 0; pass < 2; ++pass) {
        for (int i = 0; i < 256; i += pass + 1) {
            blocks[i] = mmap(NULL, page, PROT_READ | PROT_WRITE,
                             MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            assert(blocks[i] != MAP_FAILED && !blocks[i][0]);
            blocks[i][0] = i;
        }
        for (int i = 0; i < 256; ++i) {
            assert(blocks[i][0] == i);
            if (pass || !(i % 2))
                assert(munmap((void *)blocks[i], page) == 0);
        }
    }
    puts("VM discard, COW and fragmented allocation passed");
    return 0;
}
