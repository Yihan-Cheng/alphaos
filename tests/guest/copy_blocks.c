// Link the kernel copy assembly with -Wl,--wrap=memcpy,--wrap=memset -fno-builtin.
// Exercise the dispatch and block loop separately from the socket tests.
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define CAP (256 * 1024)
static uint8_t src[CAP + 64] __attribute__((aligned(64)));
static uint8_t dst[CAP + 64] __attribute__((aligned(64)));
static unsigned cases;

static int check(size_t from, size_t to, size_t len) {
    uint8_t *out = dst + 16 + to;
    const uint8_t *in = src + 16 + from;
    memset(dst, 0xa5, len + 64);
    if (memcpy(out, in, len) != out || memcmp(out, in, len)) return 0;
    for (size_t i = 0; i < 16; i++) {
        if (out[len+i] != 0xa5 || dst[to+i] != 0xa5) return 0;
    }
    cases++;
    return 1;
}

static int check_fill(size_t to, size_t len, int value) {
    uint8_t *out = dst + 16 + to;
    for (size_t i = 0; i < len + 32; ++i) dst[to+i] = 0xa5;
    if (memset(out, value, len) != out) return 0;
    for (size_t i = 0; i < len; ++i)
        if (out[i] != (uint8_t)value) return 0;
    for (size_t i = 0; i < 16; ++i)
        if (out[len+i] != 0xa5 || dst[to+i] != 0xa5) return 0;
    return 1;
}

int main(void) {
    alarm(30);
    for (size_t i = 0; i < sizeof src; ++i) src[i] = i * 73 + i / 193;
    for (size_t from = 0; from < 9; ++from) {
        for (size_t to = 0; to < 9; ++to) {
            for (size_t n = 0; n <= 193; ++n) {
                if (!check(from, to, n)) {
                    printf("COPY FAIL from=%zu to=%zu len=%zu\n", from, to, n);
                    return 1;
                }
            }
        }
    }
    const size_t sizes[] = {1000, 1024, 4096, 65495, 65536, 131072, CAP};
    for (size_t i = 0; i < sizeof sizes / sizeof sizes[0]; ++i) {
        size_t n = sizes[i];
        if (!check(0, 8, n) || !check(8, 0, n) || !check(0, 0, n-1) ||
            !check(1, 0, n) || !check(0, 1, n)) {
            printf("COPY FAIL near %zu\n", n);
            return 1;
        }
    }
    for (size_t i = 0; i < sizeof src; ++i) {
        if (src[i] != (uint8_t)(i * 73 + i / 193)) return 1;
    }
    const int fills[] = {0, 1, -1, 0x17b, -256};
    unsigned filled = 0;
    for (size_t to = 0; to <= 8; ++to) {
        for (size_t n = 0; n < 520; ++n) {
            if (n > 193 && !check(0, to, n)) return 1;
            for (size_t k = 0; k < sizeof fills / sizeof fills[0]; ++k) {
                if (!check_fill(to, n, fills[k])) {
                    printf("FILL FAIL to=%zu len=%zu value=%d\n", to, n, fills[k]);
                    return 1;
                }
                ++filled;
            }
        }
    }
    if (!check_fill(0, CAP, 0x7e) || !check_fill(8, CAP - 1, 0)) return 1;
    printf("FILL PASS cases=%u\n", filled + 2);
    printf("COPY PASS cases=%u\n", cases);
    return 0;
}
