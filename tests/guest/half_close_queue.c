#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("SHUTDOWN FAIL line=%d errno=%d %s\n", __LINE__, errno, #x); exit(1); } } while (0)
enum { N = 32 * 4096 };
static unsigned char *tx, *rx;

static void receive_all(int fd, size_t count, unsigned char value) {
    size_t offset = 0;
    while (offset < count) {
        ssize_t got = read(fd, rx + offset, count - offset);
        CHECK(got > 0 && (size_t)got <= count - offset);
        offset += got;
    }
    for (size_t i = 0; i < count; ++i) CHECK(rx[i] == value);
}

static void exercise(int server_shutdown) {
    struct sockaddr_in a = { .sin_family = AF_INET, .sin_port = htons(39875 + server_shutdown),
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    int listener = socket(AF_INET, SOCK_STREAM, 0), client = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(listener >= 0 && client >= 0 && !bind(listener, (void *)&a, sizeof a));
    CHECK(!listen(listener, 2) && !connect(client, (void *)&a, sizeof a));
    int server = accept(listener, NULL, NULL);
    CHECK(server >= 0 && !close(listener));
    int r = server_shutdown ? server : client, w = server_shutdown ? client : server;

    // Leave a partly read repeated snapshot, changed pages and bytes in the rejected direction.
    memset(tx, 0xaa, N);
    CHECK(write(w, tx, N) == N && write(w, tx, N) == N);
    memset(tx, 0xbb, N);
    CHECK(write(w, tx, N) == N && write(w, "drop", 4) == 4);
    receive_all(r, 37, 0xaa);
    // Queue reverse traffic before SHUT_RD, then append more after it.
    memset(tx, 0x35, N);
    CHECK(write(r, tx, N) == N);
    CHECK(!shutdown(r, SHUT_RD));
    CHECK(read(r, rx, 1) == 0);
    CHECK(send(w, "x", 1, MSG_NOSIGNAL) == -1 && errno == EPIPE);
    memset(tx, 0x46, N);
    CHECK(write(r, tx, N) == N && write(r, "end", 3) == 3);
    CHECK(!shutdown(r, SHUT_WR));
    // Dropping both halves of r still leaves w's input readable until EOF.
    CHECK(!close(r));
    receive_all(w, N, 0x35);
    receive_all(w, N, 0x46);
    CHECK(read(w, rx, 3) == 3 && !memcmp(rx, "end", 3));
    CHECK(read(w, rx, 1) == 0);
    CHECK(!close(w));
}

int main(void) {
    tx = mmap(NULL, N, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    rx = mmap(NULL, N, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(tx != MAP_FAILED && rx != MAP_FAILED);
    memset(rx, 0, N);
    exercise(0);
    exercise(1);
    puts("SHUTDOWN PASS client and server SHUT_RD, reverse traffic, SHUT_WR drain and EOF");
    return 0;
}
