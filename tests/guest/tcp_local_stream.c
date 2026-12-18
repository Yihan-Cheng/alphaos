// Validate loopback ordering, backpressure, readiness and half-close.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/mman.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { \
    printf("LOCAL FAIL line=%d errno=%d %s\n", __LINE__, errno, #expr); exit(1); \
} } while (0)

static int listener;
static struct sockaddr_in addr;
static unsigned char src[1024*1024], dst[32771];

static int client(void) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(fd >= 0 && connect(fd, (void *)&addr, sizeof addr) == 0);
    return fd;
}

static int server(void) {
    int fd = accept(listener, NULL, NULL);
    CHECK(fd >= 0);
    return fd;
}

static void check_bytes(int fd, size_t offset, size_t n) {
    while (n) {
        ssize_t got = read(fd, dst, n < sizeof dst ? n : sizeof dst);
        CHECK(got > 0 && (size_t)got <= n && !memcmp(dst, src+offset, got));
        n -= got;
        offset += got;
    }
}

static void pressure(void) {
    int tx = client();
    CHECK(write(tx, src, 37) == 37);
    int rx = server();
    CHECK(fcntl(tx, F_SETFL, O_NONBLOCK) == 0);
    size_t n = 37;
    for (;;) {
        CHECK(n + 48137 < sizeof src);
        ssize_t sent = write(tx, src+n, 48137);
        if (sent < 0 && errno == EAGAIN) break;
        CHECK(sent > 0);
        n += sent;
    }
    struct pollfd out = {.fd=tx, .events=POLLOUT};
    CHECK(n > 131072 && poll(&out, 1, 0) == 0);
    check_bytes(rx, 0, 131071);
    CHECK(poll(&out, 1, 500) == 1 && (out.revents & POLLOUT));
    ssize_t extra = write(tx, src+n, 131071);
    CHECK(extra > 0 && extra <= 131071);
    CHECK(shutdown(tx, SHUT_WR) == 0);
    check_bytes(rx, 131071, n + extra - 131071);
    CHECK(read(rx, dst, 1) == 0);
    CHECK(write(rx, "ok", 2) == 2);
    CHECK(read(tx, dst, 2) == 2 && !memcmp(dst, "ok", 2));
    close(rx);
    close(tx);
    printf("LOCAL pressure PASS filled=%zu extra=%zd\n", n, extra);
}

static void fallback(void) {
    int tx = client(), rx = server();
    CHECK(write(tx, src, 2351) == 2351);
    // Switch to the protocol stack while the local prefix is unread.
    ssize_t n = write(tx, src+2351, 320*1024);
    CHECK(n > 0);
    check_bytes(rx, 0, 2351+n);
    CHECK(write(tx, "!", 1) == 1 && read(rx, dst, 1) == 1 && dst[0] == '!');
    close(tx);
    CHECK(!read(rx, dst, 1));
    close(rx);
    puts("LOCAL fallback PASS");
}

static void early_reader(void) {
    int tx = client();
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        close(tx);
        usleep(30000);
        int rx = server();
        CHECK(write(rx, "x", 1) == 1);
        CHECK(read(rx, dst, 1) == 1 && dst[0] == 'y');
        close(rx);
        _exit(0);
    }
    CHECK(read(tx, dst, 1) == 1 && dst[0] == 'x');
    struct timeval timeout = {.tv_usec=20000};
    CHECK(!setsockopt(tx, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout));
    CHECK(read(tx, dst, 1) == -1 && errno == EAGAIN);
    CHECK(write(tx, "y", 1) == 1);
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && !WEXITSTATUS(status));
    close(tx);
    puts("LOCAL wake PASS");
}

static void blocking(int delayed_accept, int use_send) {
    int tx = client(), rx = delayed_accept ? -1 : server();
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        close(tx);
        usleep(delayed_accept ? 200000 : 20000);
        if (delayed_accept) rx = server();
        check_bytes(rx, 0, 900000);
        CHECK(read(rx, dst, 1) == 0);
        close(rx);
        _exit(0);
    }
    if (rx >= 0) close(rx);
    int shorts = 0;
    for (size_t offset = 0; offset < 900000; ) {
        size_t request = 1000 - offset % 1000;
        ssize_t n = use_send ? send(tx, src+offset, request, 0)
                             : write(tx, src+offset, request);
        CHECK(n > 0 && (size_t)n <= request);
        if ((size_t)n < request) ++shorts;
        offset += n;
    }
    CHECK(shutdown(tx, SHUT_WR) == 0);
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && !WEXITSTATUS(status));
    close(tx);
    printf("LOCAL blocking delayed=%d bytes=900000 short=%d via=%s\n",
           delayed_accept, shorts, use_send ? "send" : "write");
    CHECK(!shorts);
}

static void read_shutdown(void) {
    int tx = client();
    CHECK(shutdown(tx, SHUT_RD) == 0);
    int rx = server();
    struct pollfd in = {.fd=tx, .events=POLLIN};
    CHECK(poll(&in, 1, 500) == 1 && (in.revents & POLLIN));
    CHECK(read(tx, dst, 1) == 0);
    CHECK(write(tx, src, 1000) == 1000);
    check_bytes(rx, 0, 1000);
    close(tx);
    CHECK(read(rx, dst, 1) == 0);
    close(rx);
    puts("LOCAL read shutdown PASS");
}

static volatile sig_atomic_t interrupted;

static void on_signal(int sig) {
    interrupted = sig;
}

static void interrupt_write(int use_send) {
    interrupted = 0;
    int tx = client(), rx = server();
    struct sigaction action = {.sa_handler=on_signal};
    sigemptyset(&action.sa_mask);
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
    CHECK(write(tx, src, 524144) == 524144);
    int ack[2];
    CHECK(pipe(ack) == 0);
    pid_t parent = getpid(), child = fork();
    CHECK(child >= 0);
    if (!child) {
        close(tx);
        usleep(30000);
        close(ack[1]);
        CHECK(kill(parent, SIGUSR1) == 0);
        // Require a return before making any room for more data.
        struct pollfd in = {.fd=ack[0], .events=POLLIN};
        CHECK(poll(&in, 1, 500) == 1 && read(ack[0], dst, 1) == 1);
        close(ack[0]);
        check_bytes(rx, 0, 524288);
        CHECK(read(rx, dst, 1) == 0);
        close(rx);
        _exit(0);
    }
    close(rx);
    ssize_t n = use_send ? send(tx, src+524144, 1000, 0)
                         : write(tx, src+524144, 1000);
    CHECK(n == 144 && interrupted == SIGUSR1);
    close(ack[0]);
    CHECK(write(ack[1], "!", 1) == 1);
    close(ack[1]);
    close(tx);
    int status;
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && !WEXITSTATUS(status));
    puts("LOCAL interrupt PASS");
}

static void receive_range(void) {
    int tx = client(), rx = server();
    size_t page = sysconf(_SC_PAGESIZE);
    unsigned char *mem = mmap(NULL, page * 2, PROT_READ | PROT_WRITE,
                              MAP_ANONYMOUS | MAP_PRIVATE, -1, 0);
    CHECK(mem != MAP_FAILED && munmap(mem+page, page) == 0);
    CHECK(send(tx, src, 137, 0) == 137);
    CHECK(recv(rx, mem+page-137, page, 0) == 137);
    CHECK(!memcmp(src, mem+page-137, 137));
    CHECK(munmap(mem, page) == 0);
    close(tx);
    close(rx);
    puts("LOCAL receive range PASS");
}

static void parallel(void) {
    enum { COUNT = 35 };
    int tx[COUNT], rx[COUNT];
    struct pollfd in[COUNT];
    for (int i = 0; i < COUNT; ++i) {
        tx[i] = client();
        rx[i] = server();
        in[i] = (struct pollfd){.fd=rx[i], .events=POLLIN};
    }
    for (int round = 0; round < 4; ++round) {
        CHECK(!poll(in, COUNT, 0));
        for (int i = COUNT-1; i >= 0; --i)
            CHECK(write(tx[i], src+i+round, 1000) == 1000);
        CHECK(poll(in, COUNT, 500) == COUNT);
        for (int i = 0; i < COUNT; ++i) {
            CHECK(in[i].revents & POLLIN);
            check_bytes(rx[i], i+round, 1000);
        }
    }
    for (int i = 0; i < COUNT; ++i) {
        close(tx[i]);
        close(rx[i]);
    }
    puts("LOCAL parallel PASS");
}

int main(void) {
    setbuf(stdout, NULL);
    alarm(60);
    signal(SIGPIPE, SIG_IGN);
    for (size_t i=0; i<sizeof src; ++i) src[i] = 13*i + i/503;
    addr = (struct sockaddr_in){.sin_family=AF_INET, .sin_port=htons(31923),
        .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    listener = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(listener >= 0 && !bind(listener, (void *)&addr, sizeof addr) && !listen(listener, 40));
    pressure();
    fallback();
    early_reader();
    for (int use_send = 0; use_send <= 1; ++use_send) {
        blocking(0, use_send);
        blocking(1, use_send);
        interrupt_write(use_send);
    }
    read_shutdown();
    receive_range();
    parallel();
    pressure();
    close(listener);
    puts("LOCAL_STREAM PASS");
    return 0;
}
