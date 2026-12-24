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

    // Discard non-contiguous resident pages inside a VMA. Leave live
    // pages on both sides and repeat on an already sparse interval.
    p = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(p != MAP_FAILED);
    for (size_t i = 0; i < 1024; i += 3) p[i * page] = 73;
    for (int pass = 0; pass < 2; ++pass)
        assert(madvise((void *)(p + 4 * page), 1016 * page, MADV_DONTNEED) == 0);
    for (size_t i = 0; i < 1024; ++i)
        assert(p[i * page] == ((i % 3 == 0 && (i < 4 || i >= 1020)) ? 73 : 0));
    assert(munmap((void *)p, len) == 0);
    puts("VM partial sparse discard and both boundaries passed");

    // Exceed both the old cache and the current cache. A held mapping
    // must survive reuse of its neighbour. Refaults must not leak data.
    const size_t pages = 34 * 1024, bytes = page * pages;
    for (int round = 0; round < 2; ++round) {
        volatile unsigned *words = mmap(NULL, bytes, PROT_READ | PROT_WRITE,
                                        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        assert(words != MAP_FAILED);
        size_t step = page / sizeof(*words);
        for (size_t i = 0; i < pages; ++i) {
            words[i * step] = 1 + i + round;
            assert(words[i * step + 1] == 0);
            words[i * step + 1] = ~i;
        }
        for (size_t i = pages; i-- > 0;)
            assert(words[i * step] == 1 + i + round && words[i * step + 1] == (unsigned)~i);
        assert(madvise((void *)words, bytes / 2, MADV_DONTNEED) == 0);
        for (size_t i = 0; i < pages / 2; ++i) {
            words[i * step] = 0xbeef;
            assert(words[i * step + 1] == 0);
            assert(words[(i + pages / 2) * step] == 1 + i + pages / 2 + round);
        }
        assert(munmap((void *)words, bytes) == 0);
    }
    puts("VM 136 MiB page ownership and zero on reuse passed");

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
    // Reserve a known gap and a live guard. Grow and shrink the same
    // mapping, then force relocation into a free, fixed destination.
    unsigned char *region = mmap(NULL, 12 * page, PROT_READ | PROT_WRITE,
                                 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(region != MAP_FAILED);
    region[0] = 19;
    region[3 * page] = 87;
    region[5 * page] = 42;
    assert(munmap(region + 2 * page, 3 * page) == 0);
    assert(mremap(region, 2 * page, 5 * page, 0) == region);
    assert(region[0] == 19 && region[3 * page] == 0 && region[5 * page] == 42);
    region[page] = 73;
    assert(mremap(region, 5 * page, 2 * page, 0) == region);
    assert(mremap(region, 2 * page, 6 * page, 0) == MAP_FAILED && errno == ENOMEM);
    assert(region[0] == 19 && region[page] == 73 && region[5 * page] == 42);
    assert(munmap(region + 6 * page, 6 * page) == 0);
    unsigned char *dst = mremap(region, 2 * page, 6 * page,
                               MREMAP_FIXED | MREMAP_MAYMOVE, region + 6 * page);
    assert(dst == region + 6 * page && dst[0] == 19 && dst[page] == 73);
    assert(dst[5 * page] == 0 && region[5 * page] == 42);
    assert(munmap(region + 5 * page, 7 * page) == 0);
    puts("VM in-place resize, collision and relocation passed");
    puts("VM discard, COW and fragmented allocation passed");
    return 0;
}
