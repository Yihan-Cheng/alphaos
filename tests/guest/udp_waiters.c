#define _GNU_SOURCE
#include <arpa/inet.h>
#include <assert.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

static int readable(int fd, int ms)
{
    struct pollfd p = { .fd = fd, .events = POLLIN };
    int n = poll(&p, 1, ms);
    assert(n >= 0);
    return n == 1 && (p.revents & POLLIN);
}

// A second poller must not steal a blocked receiver's wakeup, even if
// that poller has already returned by the time the datagram arrives.
static int trial(int blocking_recv)
{
    struct sockaddr_in addr = { .sin_family = AF_INET,
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    socklen_t len = sizeof addr;
    int rx = socket(AF_INET, SOCK_DGRAM, 0);
    int tx = socket(AF_INET, SOCK_DGRAM, 0);
    int report[2], ok = 1;
    char c;
    assert(rx >= 0 && tx >= 0 && pipe(report) == 0);
    assert(bind(rx, (void *)&addr, len) == 0);
    assert(getsockname(rx, (void *)&addr, &len) == 0 && addr.sin_port);
    int count = blocking_recv ? 1 : 2;
    pid_t children[2];
    for (int i = 0; i < count; ++i) {
        children[i] = fork();
        assert(children[i] >= 0);
        if (!children[i]) {
            close(report[0]);
            assert(!readable(rx, 0));
            assert(write(report[1], "r", 1) == 1);
            if (blocking_recv) {
                assert(recv(rx, &c, 1, 0) == 1 && c == 'x');
            } else {
                assert(readable(rx, -1));
            }
            assert(write(report[1], "d", 1) == 1);
            _exit(0);
        }
        assert(read(report[0], &c, 1) == 1 && c == 'r');
        usleep(20000);
    }
    close(report[1]);
    if (blocking_recv)
        assert(!readable(rx, 10));
    assert(sendto(tx, "x", 1, 0, (void *)&addr, len) == 1);
    for (int i = 0; i < count; ++i) {
        if (!readable(report[0], 500)) {
            ok = 0;
            break;
        }
        assert(read(report[0], &c, 1) == 1 && c == 'd');
    }
    for (int i = 0; i < count; ++i) {
        int status;
        if (!ok)
            kill(children[i], SIGKILL);
        assert(waitpid(children[i], &status, 0) == children[i]);
        if (ok)
            assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    }
    if (!blocking_recv)
        assert(recv(rx, &c, 1, 0) == 1 && c == 'x');
    assert(!ok || !readable(rx, 0));
    close(report[0]);
    close(rx);
    close(tx);
    return ok;
}

int main(void)
{
    int both = trial(0);
    int mixed = trial(1);
    printf("UDP waiters poll+poll=%d recv+expired-poll=%d\n", both, mixed);
    return !(both && mixed);
}
