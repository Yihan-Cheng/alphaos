// Fixed payload probe. One outstanding message, connected loopback sockets.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("FAIL %d errno=%d\n", __LINE__, errno); exit(1); } } while (0)
#define TOTAL (256 * 1024)
static unsigned char src[TOTAL] __attribute__((aligned(4096)));
static unsigned char dst[TOTAL] __attribute__((aligned(4096)));

static long now(void) {
    struct timeval t;
    CHECK(gettimeofday(&t, NULL) == 0);
    return t.tv_sec * 1000000L + t.tv_usec;
}

static void storage(int fd, int size, int round) {
    for (int op = 0; op < 4; ++op) {
        CHECK(lseek(fd, 0, SEEK_SET) == 0);
        if (op & 1) memset(dst, 0, TOTAL);
        long t = now();
        for (int pos = 0; pos < TOTAL; pos += size) {
            ssize_t ret;
            switch (op) {
            case 0: ret = write(fd, src + pos, size); break;
            case 1: ret = read(fd, dst + pos, size); break;
            case 2: ret = pwrite(fd, src + pos, size, pos); break;
            default: ret = pread(fd, dst + pos, size, pos);
            }
            CHECK(ret == size);
        }
        long elapsed = now() - t;
        if (op & 1) CHECK(!memcmp(src, dst, TOTAL));
        printf("PATH file %d %d %d %ld\n", round, size, op, elapsed);
    }
}

static void network(int type) {
    struct sockaddr_in addr = {
        .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK),
        .sin_port = htons(31142 + type),
    };
    int server = socket(AF_INET, type, 0), tx = socket(AF_INET, type, 0);
    CHECK(server >= 0 && tx >= 0);
    CHECK(!bind(server, (void *)&addr, sizeof addr));
    int tcp = type == SOCK_STREAM;
    if (tcp) CHECK(!listen(server, 4));
    CHECK(!connect(tx, (void *)&addr, sizeof addr));
    int rx = tcp ? accept(server, NULL, NULL) : server;
    CHECK(rx >= 0);
    for (int round = 0; round < 6; ++round) {
        // Include a non-power-of-two message to exercise the tail copy.
        const int sizes[] = {1024, 4096, 16384, 1000};
        for (size_t i = 0; i < sizeof sizes / sizeof sizes[0]; ++i) {
            int size = sizes[i];
            int total = TOTAL / size * size;
            memset(dst, 0, TOTAL);
            long send_us = 0, recv_us = 0;
            int reads = 0;
            for (int pos = 0; pos < total; pos += size) {
                long t = now();
                CHECK(send(tx, src + pos, size, 0) == size);
                long mid = now();
                int used = 0;
                while (used < size) {
                    ssize_t n = recv(rx, dst + pos + used, size - used, 0);
                    CHECK(n > 0 && (tcp || n == size));
                    used += n;
                    ++reads;
                }
                recv_us += now() - mid;
                send_us += mid - t;
            }
            CHECK(!memcmp(src, dst, total));
            printf("PATH %s %d %d %ld %ld %d\n", tcp ? "tcp" : "udp",
                   round, size, send_us, recv_us, reads);
        }
    }
    close(tx);
    if (tcp) close(rx);
    close(server);
}

int main(void) {
    setbuf(stdout, NULL);
    for (int i = 0; i < TOTAL; ++i) src[i] = (i * 37 + i / 1024) % 251;
    int fd = open("/data", O_CREAT | O_TRUNC | O_RDWR, 0600);
    CHECK(fd >= 0);
    for (int round = 0; round < 6; ++round)
        for (int size = 1024; size <= 16384; size *= 4)
            storage(fd, size, round);
    CHECK(!close(fd));
    network(SOCK_DGRAM);
    network(SOCK_STREAM);
    puts("PATH PASS");
    return 0;
}
