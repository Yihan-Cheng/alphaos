#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("SOCKET SPAN FAIL line %d errno %d\n", __LINE__, errno); exit(1); } } while (0)
enum { PAGE = 4096, N = 16, RW = PROT_READ | PROT_WRITE, ANON = MAP_ANONYMOUS | MAP_PRIVATE };

int main(void) {
    alarm(15);
    struct sockaddr_in addr = { .sin_family = AF_INET, .sin_port = htons(39421),
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    int server = socket(AF_INET, SOCK_STREAM, 0), tx = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(server >= 0 && tx >= 0);
    CHECK(!bind(server, (void *)&addr, sizeof(addr)) && !listen(server, 4));
    CHECK(!connect(tx, (void *)&addr, sizeof(addr)));
    int rx = accept(server, NULL, NULL);
    CHECK(rx >= 0 && !close(server));
    char *map = mmap(NULL, 2 * PAGE, RW, ANON, -1, 0);
    CHECK(map != MAP_FAILED);
    char *p = map + PAGE - N / 2;
    char data[N], buf[N];
    memset(p - 1, '.', N + 2);
    for (int i = 0; i < 5; ++i) {
        memset(data, 'A' + i, N);
        CHECK(write(tx, data, N) == N && read(rx, p, N) == N);
        CHECK(!memcmp(p, data, N) && p[-1] == '.' && p[N] == '.');
        CHECK(write(tx, p, N) == N && read(rx, buf, N) == N && !memcmp(buf, data, N));
    }
    // A warmed writable span must not survive losing access to its second half.
    CHECK(!mprotect(map + PAGE, PAGE, PROT_READ));
    memset(data, 'F', N);
    CHECK(write(tx, data, N) == N);
    CHECK(read(rx, p, N) == -1 && errno == EFAULT);
    CHECK(!memcmp(p, buf, N));
    CHECK(!mprotect(map + PAGE, PAGE, RW));
    CHECK(read(rx, p, N) == N && !memcmp(p, data, N));
    CHECK(write(tx, p, N) == N && read(rx, buf, N) == N);
    CHECK(mmap(map + PAGE, PAGE, PROT_NONE, ANON | MAP_FIXED, -1, 0) == map + PAGE);
    CHECK(write(tx, p, N) == -1 && errno == EFAULT);
    struct pollfd f = {rx, POLLIN, 0};
    CHECK(poll(&f, 1, 0) == 0);
    CHECK(mmap(map + PAGE, PAGE, RW, ANON | MAP_FIXED, -1, 0) == map + PAGE);
    CHECK(!memcmp(p + N / 2, (char[N/2]){0}, N / 2));
    CHECK(write(tx, data, N) == N && read(rx, p, N) == N && !memcmp(p, data, N));

    // Only the child may observe its receive after fork breaks both private pages.
    int child = fork(), status;
    CHECK(child >= 0);
    if (!child) {
        CHECK(!close(tx));
        struct pollfd pair[] = {{rx, POLLIN, 0}, {rx, POLLIN, 0}};
        CHECK(poll(pair, 2, 2000) == 2);
        CHECK(pair[0].revents == POLLIN && pair[1].revents == POLLIN);
        CHECK(read(rx, p, N) == N && !memcmp(p, "abcdefghijklmnop", N));
        CHECK(poll(pair, 1, 2000) == 1 && (pair[0].revents & (POLLIN | POLLHUP)));
        CHECK(read(rx, p, N) == 0);
        _exit(0);
    }
    usleep(10000);
    CHECK(write(tx, "abcdefghijklmnop", N) == N);
    usleep(10000);
    CHECK(!shutdown(tx, SHUT_WR));
    CHECK(waitpid(child, &status, 0) == child && !status);
    CHECK(!memcmp(p, data, N));
    CHECK(!close(tx) && !close(rx) && !munmap(map, 2 * PAGE));
    puts("SOCKET SPAN PASS two-page permissions, remap, fork COW, duplicate wait and EOF");
    return 0;
}
