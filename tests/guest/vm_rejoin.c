#define _GNU_SOURCE
#include <sys/mman.h>
#include <stdio.h>
#include <stdlib.h>
#include <errno.h>

enum { P = 4096, RW = PROT_READ | PROT_WRITE };

#define CHECK(x) do { if (!(x)) { \
    printf("REJOIN FAIL line %d guard=%d resident=%d errno=%d\n", \
           __LINE__, guard, resident, errno); exit(1); \
} } while (0)

static void check_guard(int guard, int resident) {
    unsigned char *p = mmap(NULL, 8 * P, RW, MAP_ANONYMOUS | MAP_PRIVATE, -1, 0);
    CHECK(p != MAP_FAILED);
    if (resident)
        for (int i = 0; i < 8; i++) p[i * P] = 0x41 + i;

    CHECK(mprotect(p + guard * P, P, PROT_NONE) == 0);
    CHECK(mprotect(p + guard * P, P, RW) == 0);
    // mremap validates that the entire old extent is one mapping.
    CHECK(mremap(p, 8 * P, 7 * P, 0) == p);
    for (int i = 0; i < 7; i++) {
        CHECK(p[i * P] == (resident ? 0x41 + i : 0));
        p[i * P] = 0x61 + i;
    }
    for (int i = 0; i < 7; i++) CHECK(p[i * P] == 0x61 + i);
    CHECK(munmap(p, 7 * P) == 0);
}

int main(void) {
    for (int resident = 0; resident < 2; resident++) {
        check_guard(7, resident);
        check_guard(0, resident);
        check_guard(3, resident);
    }
    puts("REJOIN PASS first/middle/last guards, empty + resident, shrink and data");
    return 0;
}
