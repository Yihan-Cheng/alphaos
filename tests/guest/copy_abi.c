/* Link with os/src/utils/bulk_{rv64,la64}.S compiled with
 * -Dmemcpy=alpha_copy_abi. Check the return pointer and both guard regions. */
#include <stdio.h>
#include <string.h>
extern void *alpha_copy_abi(void *, const void *, size_t);
static unsigned char src[8320] __attribute__((aligned(64)));
static unsigned char dst[8320] __attribute__((aligned(64)));

int main(void) {
    int cases = 0;
    for (int i = 0; i < sizeof src; ++i) src[i] = (unsigned char)(i * 37 + 19);
    for (int from = 0; from < 8; ++from) {
        for (int to = 8; to < 16; ++to) {
            static const int sizes[] = {255, 256, 257, 511, 512, 513, 4095, 4096, 8193};
            for (int k = 0; k < 131 + sizeof sizes / sizeof *sizes; ++k) {
                int n = k < 131 ? k : sizes[k - 131];
                memset(dst, 0xdd, to + n + 8);
                if (alpha_copy_abi(dst + to, src + from, n) != dst + to ||
                    memcmp(dst + to, src + from, n)) return 1;
                for (int i = 0; i < 8; ++i)
                    if (dst[to-1-i] != 0xdd || dst[to+n+i] != 0xdd) return 2;
                ++cases;
            }
        }
    }
    printf("COPY ABI PASS %d alignments and lengths with guards\n", cases);
    return 0;
}
