#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/select.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("LISTEN POLL FAIL line %d errno %d\n", __LINE__, errno); exit(1); } } while (0)

static int open_client(const struct sockaddr_in *address) {
    int s = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(s >= 0 && !connect(s, (const void *)address, sizeof(*address)));
    return s;
}

static void exercise(int wildcard) {
    struct sockaddr_in addr = { .sin_family = AF_INET, .sin_port = htons(39374 + wildcard),
        .sin_addr.s_addr = htonl(wildcard ? INADDR_ANY : INADDR_LOOPBACK) };
    int server = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(server >= 0 && !bind(server, (void *)&addr, sizeof(addr)) && !listen(server, 4));
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int rx = socket(AF_INET, SOCK_DGRAM, 0), tx = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(rx >= 0 && tx >= 0 && !bind(rx, (void *)&addr, sizeof(addr)));
    CHECK(!connect(tx, (void *)&addr, sizeof(addr)));
    struct pollfd fds[] = {{server, POLLIN | POLLOUT, 0}, {rx, POLLIN, 0}};
    CHECK(poll(fds, 2, 0) == 0 && !fds[0].revents && !fds[1].revents);
    CHECK(write(tx, "Q", 1) == 1);
    CHECK(poll(fds, 2, 500) == 1 && !fds[0].revents && fds[1].revents == POLLIN);
    fd_set r, w;
    FD_ZERO(&r); FD_SET(rx, &r); FD_SET(server, &r);
    FD_ZERO(&w); FD_SET(server, &w);
    struct timeval tv = {1, 0};
    CHECK(select((rx > server ? rx : server) + 1, &r, &w, NULL, &tv) == 1);
    CHECK(FD_ISSET(rx, &r) && !FD_ISSET(server, &r) && !FD_ISSET(server, &w));
    int client = open_client(&addr);
    CHECK(poll(fds, 2, 0) == 2 && fds[0].revents == POLLIN && fds[1].revents == POLLIN);
    // Readiness must not consume a connection or a datagram.
    char ch;
    int peer = accept(server, NULL, NULL);
    CHECK(peer >= 0 && read(rx, &ch, 1) == 1 && ch == 'Q');
    CHECK(!close(client) && !close(peer) && poll(fds, 2, 2) == 0);
    int high = dup2(server, 70);
    CHECK(high == 70);
    client = open_client(&addr);
    FD_ZERO(&r); FD_SET(high, &r); FD_SET(server, &r);
    tv = (struct timeval){0, 0};
    CHECK(select(high + 1, &r, NULL, NULL, &tv) == 2);
    CHECK(FD_ISSET(server, &r) && FD_ISSET(high, &r));
    peer = accept(high, NULL, NULL);
    CHECK(peer >= 0 && !close(peer) && !close(high) && !close(client));

    // A task doing a zero-time poll on a dup must not displace another
    // process which is already asleep on this same listener.
    int sync[2], status;
    CHECK(!pipe(sync));
    int child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(write(sync[1], "R", 1) == 1);
        FD_ZERO(&r); FD_SET(server, &r);
        CHECK(select(server + 1, &r, NULL, NULL, NULL) == 1 && FD_ISSET(server, &r));
        peer = accept(server, NULL, NULL);
        CHECK(peer >= 0 && write(peer, "A", 1) == 1);
        _exit(0);
    }
    CHECK(read(sync[0], &ch, 1) == 1);
    usleep(5000);
    for (int i = 0; i < 8; ++i) CHECK(poll(fds, 2, 0) == 0);
    client = open_client(&addr);
    struct pollfd ready = {client, POLLIN, 0};
    int n = poll(&ready, 1, 1500);
    if (n != 1) kill(child, SIGKILL);
    CHECK(waitpid(child, &status, 0) == child && !status && n == 1);
    CHECK(read(client, &ch, 1) == 1 && ch == 'A');
    CHECK(!close(sync[0]) && !close(sync[1]) && !close(client));
    CHECK(!close(rx) && !close(tx) && !close(server));
}

int main(void) {
    alarm(12);
    exercise(0);
    exercise(1);
    puts("LISTEN POLL PASS loopback, wildcard, mixed UDP, timeout, dup and blocking wake");
    return 0;
}
