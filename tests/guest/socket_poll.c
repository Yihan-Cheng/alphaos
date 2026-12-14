// A stale poll registration must not consume the wakeup intended for a
// blocked reader or writer. Exercise both directions and UDP readiness.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { \
    printf("POLL FAIL line=%d errno=%d\n", __LINE__, errno); exit(1); \
} } while (0)

static void writer_wakeup(void) {
    int p[2], status;
    CHECK(!pipe(p));
    struct pollfd out = {.fd=p[1], .events=POLLOUT};
    static char data[4096];
    // Fill the pipe until POLLOUT clears, independent of its capacity.
    int blocks = 0;
    while (poll(&out, 1, 0) == 1) {
        CHECK(++blocks <= 256 && write(p[1], data, sizeof data) == sizeof data);
    }
    CHECK(blocks > 0 && poll(&out, 1, 0) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(write(p[1], "z", 1) == 1);
        _exit(0);
    }
    usleep(20000);
    CHECK(read(p[0], data, sizeof data) == sizeof data);
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && !WEXITSTATUS(status));
    for (int i = 1; i < blocks; ++i) CHECK(read(p[0], data, sizeof data) == sizeof data);
    CHECK(read(p[0], data, 1) == 1 && data[0] == 'z');
    close(p[0]);
    close(p[1]);
}

int main(void) {
    setbuf(stdout, NULL);
    alarm(20);
    int pipefd[2], sockets[4];
    CHECK(pipe(pipefd) == 0);
    struct sockaddr_in addr[4];
    struct pollfd fds[6] = {{.fd=pipefd[0], .events=POLLIN}};
    for (int i = 0; i < 4; ++i) {
        addr[i] = (struct sockaddr_in){
            .sin_family=AF_INET, .sin_port=htons(31520+i),
            .sin_addr.s_addr=htonl(INADDR_LOOPBACK)
        };
        sockets[i] = socket(AF_INET, SOCK_DGRAM, 0);
        CHECK(sockets[i] >= 0 && !bind(sockets[i], (void *)&addr[i], sizeof addr[i]));
        fds[i+1] = (struct pollfd){.fd=sockets[i], .events=POLLIN};
    }
    fds[5] = fds[4];
    CHECK(poll(fds, 6, 0) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    char c;
    if (!child) {
        usleep(20000);
        CHECK(sendto(sockets[0], "a", 1, 0, (void *)&addr[3], sizeof addr[3]) == 1);
        CHECK(read(pipefd[0], &c, 1) == 1 && c == 'x');
        usleep(20000);
        CHECK(sendto(sockets[0], "b", 1, 0, (void *)&addr[2], sizeof addr[2]) == 1);
        CHECK(read(pipefd[0], &c, 1) == 1 && c == 'y');
        _exit(0);
    }
    CHECK(poll(fds, 6, 2000) == 2);
    for (int i = 0; i < 6; ++i) CHECK(fds[i].revents == (i >= 4 ? POLLIN : 0));
    CHECK(read(sockets[3], &c, 1) == 1 && c == 'a');
    CHECK(write(pipefd[1], "x", 1) == 1);
    fd_set set;
    FD_ZERO(&set);
    for (int i = 0; i < 4; ++i) FD_SET(sockets[i], &set);
    struct timeval timeout = {.tv_sec=2};
    CHECK(select(sockets[3]+1, &set, NULL, NULL, &timeout) == 1);
    CHECK(FD_ISSET(sockets[2], &set));
    CHECK(read(sockets[2], &c, 1) == 1 && c == 'b');
    CHECK(write(pipefd[1], "y", 1) == 1);
    int status;
    CHECK(waitpid(child,&status,0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(poll(fds, 6, 10) == 0);
    fds[0].fd = -1;
    fds[1].events = POLLOUT;
    CHECK(poll(fds, 6, 0) == 1 && fds[1].revents == POLLOUT);
    writer_wakeup();
    puts("SOCKET_POLL PASS");
    return 0;
}
