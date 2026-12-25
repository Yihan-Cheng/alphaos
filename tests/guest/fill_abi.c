/* Link the same bulk_*.S object as copy_abi, with -Dmemset=alpha_fill_abi. */
#include <stdio.h>
#include <string.h>
extern void *alpha_fill_abi(void *, int, size_t);
static unsigned char buf[8320] __attribute__((aligned(64)));

int main(void) {
    const int vals[] = {0, 1, -1, 0x123456ab, -256};
    const int extra[] = {255, 256, 257, 511, 512, 513, 4095, 4096, 8193};
    int cases = 0;
    for (int off = 16; off < 24; off++) {
        for (int c = 0; c < sizeof(vals)/sizeof(*vals); c++) {
            for (int k = 0; k < 131 + sizeof(extra)/sizeof(*extra); k++) {
                int n = k < 131 ? k : extra[k-131];
                unsigned char *p = buf + off;
                memset(buf, 0xdd, off + n + 16);
                if (alpha_fill_abi(p, vals[c], n) != p) return 1;
                for (int i = 0; i < n; ++i)
                    if (p[i] != (unsigned char)vals[c]) return 2;
                for (int i = 0; i < 16; ++i)
                    if (p[-1-i] != 0xdd || p[n+i] != 0xdd) return 3;
                cases++;
            }
        }
    }
    printf("FILL ABI PASS %d alignments, lengths and byte patterns with guards\n", cases);
    return 0;
}
