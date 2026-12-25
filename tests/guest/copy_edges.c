/* Guard both sides of a 2-page span. A single aligned load or store
 * on a neighbouring page will abort the process. */
#define _GNU_SOURCE
#include <sys/mman.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
extern void *alpha_copy_abi(void *, const void *, size_t);
extern void *alpha_move_abi(void *, const void *, size_t);

enum { P = 4096, SPAN = 2 * P };
static unsigned char reference[SPAN];

static unsigned char *guarded(void) {
    unsigned char *p = mmap(NULL, 4 * P, PROT_NONE, MAP_ANONYMOUS | MAP_PRIVATE, -1, 0);
    if (p == MAP_FAILED || mprotect(p + P, SPAN, PROT_READ | PROT_WRITE)) return NULL;
    return p + P;
}

int main(void) {
    unsigned char *src = guarded(), *dst = guarded();
    if (!src || !dst) return 1;
    for (int i = 0; i < SPAN; i++) src[i] = i * 31 + (i >> 7);
    if (mprotect(src, SPAN, PROT_READ)) return 2;
    unsigned cases = 0;
    const int sizes[] = {63, 64, 65, 77, 79, 80, 81, 95, 96, 143, 191, 260, 512, 4093, 4101, 8177};
    for (unsigned k = 0; k < sizeof sizes / sizeof *sizes; k++) {
        int n = sizes[k];
        for (int edge = 0; edge <= 1; edge++) {
            int at = edge ? SPAN - n : 0;
            for (int shift = 1; shift <= 7; shift++) {
                int other = edge ? at - shift : shift;
                for (int reverse = 0; reverse <= 1; reverse++) {
                    int from = reverse ? other : at;
                    int to = reverse ? at : other;
                    memset(dst, 0xd1, SPAN);
                    memset(reference, 0xd1, SPAN);
                    memcpy(reference + to, src + from, n);
                    if (alpha_copy_abi(dst + to, src + from, n) != dst + to ||
                        memcmp(dst, reference, SPAN)) return 3;
                    memcpy(dst, src, SPAN);
                    memcpy(reference, src, SPAN);
                    memcpy(reference + to, src + from, n);
                    if (alpha_move_abi(dst + to, dst + from, n) != dst + to ||
                        memcmp(dst, reference, SPAN)) return 4;
                    cases += 2;
                }
            }
        }
    }
    if (munmap(src - P, 4 * P) || munmap(dst - P, 4 * P)) return 5;
    printf("COPY EDGE PASS %u copies and overlapping moves at inaccessible pages\n", cases);
    return 0;
}
