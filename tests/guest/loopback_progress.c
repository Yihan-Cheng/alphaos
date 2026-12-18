// Queue hits, wakeups and backpressure on the real IPv4 loopback paths.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { \
    printf("FAIL line=%d errno=%d %s\n", __LINE__, errno, #expr); \
    _exit(1); \
} } while (0)

static struct sockaddr_in local(unsigned short port) {
    return (struct sockaddr_in){
        .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK),
        .sin_port = htons(port),
    };
}

static void join(pid_t pid) {
    int status;
    CHECK(waitpid(pid, &status, 0) == pid);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void udp_burst(int tx, int rx) {
    // Mix short and large datagrams and verify packet boundaries after every drain.
    static unsigned char input[65507], output[65507];
    const size_t sizes[] = {16383, 16384, 65507, 65507, 65507};
    for (unsigned round = 0; round < 16; ++round) {
        for (unsigned i = 0; i < 5; ++i) {
            memset(input, round * 5 + i, sizes[i]);
            CHECK(send(tx, input, sizes[i], 0) == (ssize_t)sizes[i]);
        }
        for (unsigned i = 0; i < 5; ++i) {
            memset(input, round * 5 + i, sizes[i]);
            CHECK(read(rx, output, sizeof output) == (ssize_t)sizes[i]);
            CHECK(!memcmp(output, input, sizes[i]));
        }
    }
    puts("UDP burst PASS");
}

// A complete IPv4 address fits at the end of a mapped page, even
// when a larger sockaddr union would cross into the guard page.
static void udp_guard_page(int tx, int rx, struct sockaddr_in dest) {
    size_t page = sysconf(_SC_PAGESIZE);
    unsigned char *mem = mmap(NULL, 2*page, PROT_READ | PROT_WRITE,
                              MAP_ANONYMOUS | MAP_PRIVATE, -1, 0);
    CHECK(mem != MAP_FAILED && munmap(mem+page, page) == 0);
    unsigned char *edge = mem + page - sizeof dest;
    memcpy(edge, &dest, sizeof dest);
    CHECK(sendto(tx, "edge", 4, 0, (void *)edge, sizeof dest) == 4);
    CHECK(recv(rx, mem+page-4, page, 0) == 4);
    CHECK(!memcmp(mem+page-4, "edge", 4));
    CHECK(sendto(tx, "x", 1, 0, (void *)(edge+1), sizeof dest) == -1 && errno == EFAULT);
    CHECK(munmap(mem, page) == 0);
    puts("UDP guard page PASS");
}

// Stop reading until the receiver has no room for another whole packet.
// The failed send must be observable, with no partial or reordered payload.
static void udp_capacity(void) {
    static unsigned char input[65507], output[65507];
    int tx = socket(AF_INET, SOCK_DGRAM, 0);
    int rx = socket(AF_INET, SOCK_DGRAM, 0);
    int other = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in src = local(31411), dst = local(31412);
    CHECK(tx >= 0 && rx >= 0 && other >= 0);
    CHECK(!bind(tx, (void *)&src, sizeof src));
    CHECK(!bind(rx, (void *)&dst, sizeof dst));
    CHECK(!connect(rx, (void *)&src, sizeof src));
    CHECK(!connect(tx, (void *)&dst, sizeof dst));
    CHECK(sendto(other, "alien", 5, 0, (void *)&dst, sizeof dst) == 5);
    struct pollfd slot = {.fd = rx, .events = POLLIN};
    CHECK(poll(&slot, 1, 0) == 0);

    int accepted = 0;
    for (; accepted < 32; ++accepted) {
        memset(input, accepted, sizeof input);
        ssize_t n = send(tx, input, sizeof input, 0);
        if (n < 0) {
            CHECK(errno == ENOBUFS);
            break;
        }
        CHECK(n == sizeof input);
    }
    CHECK(accepted > 0 && accepted < 32);
    for (int i = 0; i < accepted; ++i) {
        memset(input, i, sizeof input);
        CHECK(recv(rx, output, sizeof output, 0) == sizeof output);
        CHECK(!memcmp(output, input, sizeof input));
    }
    CHECK(poll(&slot, 1, 0) == 0);
    CHECK(send(tx, "ok", 2, 0) == 2);
    CHECK(recv(rx, output, sizeof output, 0) == 2 && !memcmp(output, "ok", 2));
    close(other);
    close(rx);
    close(tx);
    puts("UDP capacity PASS");
}

static void udp(void) {
    int rx = socket(AF_INET, SOCK_DGRAM, 0);
    int tx = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in r = local(31401), s = local(31402), from = {0};
    socklen_t len = sizeof from;
    char buf[16];
    CHECK(rx >= 0 && tx >= 0);
    CHECK(bind(rx, (void *)&r, sizeof r) == 0);
    CHECK(bind(tx, (void *)&s, sizeof s) == 0);
    udp_guard_page(tx, rx, r);
    CHECK(connect(tx, (void *)&r, sizeof r) == 0);
    CHECK(send(tx, "", 0, 0) == 0);
    CHECK(send(tx, "truncate", 8, 0) == 8);
    CHECK(send(tx, "tail", 4, 0) == 4);
    CHECK(recvfrom(rx, buf, sizeof buf, 0, (void *)&from, &len) == 0);
    CHECK(from.sin_port == s.sin_port && from.sin_addr.s_addr == s.sin_addr.s_addr);
    CHECK(recv(rx, buf, 3, 0) == 3 && !memcmp(buf, "tru", 3));
    CHECK(recv(rx, buf, sizeof buf, 0) == 4 && !memcmp(buf, "tail", 4));
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        usleep(30000);
        CHECK(send(tx, "wake", 4, 0) == 4);
        // Keep SIGCHLD out of the parent's blocking receive.
        CHECK(recv(tx, buf, sizeof buf, 0) == 1 && buf[0] == 'a');
        _exit(0);
    }
    CHECK(recv(rx, buf, sizeof buf, 0) == 4 && !memcmp(buf, "wake", 4));
    CHECK(sendto(rx, "a", 1, 0, (void *)&s, sizeof s) == 1);
    join(pid);
    CHECK(fcntl(rx, F_SETFL, O_NONBLOCK) == 0);
    CHECK(recv(rx, buf, sizeof buf, 0) == -1 && errno == EAGAIN);
    CHECK(send(tx, "after", 5, 0) == 5);
    CHECK(recv(rx, buf, sizeof buf, 0) == 5 && !memcmp(buf, "after", 5));
    CHECK(send(tx, "drop", 4, 0) == 4);
    CHECK(recv(rx, buf, 0, 0) == 0);
    CHECK(recv(rx, buf, sizeof buf, 0) == -1 && errno == EAGAIN);
    CHECK(send(tx, "fault", 5, 0) == 5);
    CHECK(syscall(SYS_recvfrom, rx, (void *)-1, 5, 0, NULL, NULL) == -1 && errno == EFAULT);
    CHECK(recv(rx, buf, sizeof buf, 0) == -1 && errno == EAGAIN);
    CHECK(send(tx, "read", 4, 0) == 4);
    CHECK(read(rx, buf, sizeof buf) == 4 && !memcmp(buf, "read", 4));
    udp_burst(tx, rx);
    close(tx);
    close(rx);
    puts("UDP queue PASS");
}

// Keep five queues active, with a bounded number of packets outstanding
// on each. Check the source and the full payload in both directions.
static void udp_parallel(void) {
    enum { STREAMS = 5, ROUNDS = 24, BURST = 3, LEN = 32768 };
    static unsigned char payload[LEN], expected[LEN];
    int rx[STREAMS], tx[STREAMS];
    for (int i = 0; i < STREAMS; ++i) {
        struct sockaddr_in src = local(31500 + i), dst = local(31600 + i);
        tx[i] = socket(AF_INET, SOCK_DGRAM, 0);
        rx[i] = socket(AF_INET, SOCK_DGRAM, 0);
        CHECK(tx[i] >= 0 && rx[i] >= 0);
        CHECK(!bind(tx[i], (void *)&src, sizeof src));
        CHECK(!bind(rx[i], (void *)&dst, sizeof dst));
        CHECK(!connect(tx[i], (void *)&dst, sizeof dst));
        CHECK(!connect(rx[i], (void *)&src, sizeof src));
    }
    pid_t child = fork();
    CHECK(child >= 0);
    for (int round = 0; round < ROUNDS; ++round) {
        int sending = (child == 0) == (round % 2 == 0);
        for (int seq = 0; seq < BURST; ++seq) {
            for (int i = 0; i < STREAMS; ++i) {
                int fd = child ? rx[i] : tx[i];
                unsigned id = (round * BURST + seq) * STREAMS + i;
                memset(expected, id, LEN);
                memcpy(expected, &id, sizeof id);
                if (sending) {
                    CHECK(send(fd, expected, LEN, 0) == LEN);
                } else {
                    struct sockaddr_in from = {0};
                    socklen_t size = sizeof from;
                    CHECK(recvfrom(fd, payload, LEN, 0, (void *)&from, &size) == LEN);
                    CHECK(size == sizeof from && from.sin_port == htons((child ? 31500 : 31600) + i));
                    CHECK(from.sin_addr.s_addr == htonl(INADDR_LOOPBACK));
                    CHECK(!memcmp(payload, expected, LEN));
                }
            }
        }
    }
    if (!child) _exit(0);
    join(child);
    for (int i = 0; i < STREAMS; ++i) {
        close(rx[i]);
        close(tx[i]);
    }
    puts("UDP parallel PASS");
}

static volatile sig_atomic_t caught;

static void note_signal(int signum) {
    caught = signum;
}

// A fresh child has never armed a read wait. Require notification of
// EINTR before releasing any socket data, then retry with SIGUSR1 masked.
static void interrupted_recv(int type, unsigned short port) {
    int listener = socket(AF_INET, type, 0);
    int tx = socket(AF_INET, type, 0);
    struct sockaddr_in addr = local(port);
    CHECK(listener >= 0 && tx >= 0);
    CHECK(bind(listener, (void *)&addr, sizeof addr) == 0);
    if (type == SOCK_STREAM) CHECK(listen(listener, 1) == 0);
    CHECK(connect(tx, (void *)&addr, sizeof addr) == 0);
    int rx = type == SOCK_STREAM ? accept(listener, NULL, NULL) : listener;
    CHECK(rx >= 0);

    int done[2];
    CHECK(pipe(done) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    char ch;
    if (!child) {
        struct sigaction action = {.sa_handler = note_signal};
        sigemptyset(&action.sa_mask);
        CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
        CHECK(write(done[1], "r", 1) == 1);
        CHECK(recv(rx, &ch, 1, 0) == -1 && errno == EINTR && caught == SIGUSR1);
        sigset_t mask;
        sigemptyset(&mask);
        sigaddset(&mask, SIGUSR1);
        CHECK(sigprocmask(SIG_BLOCK, &mask, NULL) == 0);
        caught = 0;
        CHECK(write(done[1], "i", 1) == 1);
        CHECK(recv(rx, &ch, 1, 0) == 1 && ch == 'x' && !caught);
        CHECK(sigprocmask(SIG_UNBLOCK, &mask, NULL) == 0 && caught == SIGUSR1);
        _exit(0);
    }
    CHECK(read(done[0], &ch, 1) == 1 && ch == 'r');
    usleep(30000);
    CHECK(kill(child, SIGUSR1) == 0);
    struct pollfd p = {.fd = done[0], .events = POLLIN};
    int woke = poll(&p, 1, 500);
    if (woke == 1) {
        CHECK(read(done[0], &ch, 1) == 1 && ch == 'i');
        CHECK(kill(child, SIGUSR1) == 0);
    }
    CHECK(send(tx, "x", 1, 0) == 1);
    join(child);
    CHECK(woke == 1);

    // Explicitly ignored signals and the default SIGCHLD from a peer
    // exiting right after send must not turn the receive into EINTR.
    struct sigaction ignore = {.sa_handler = SIG_IGN}, old;
    sigemptyset(&ignore.sa_mask);
    CHECK(sigaction(SIGUSR2, &ignore, &old) == 0);
    struct sigaction current;
    CHECK(sigaction(SIGUSR2, NULL, &current) == 0 && current.sa_handler == SIG_IGN);
    CHECK(sigaction(SIGCHLD, NULL, &current) == 0 && current.sa_handler == SIG_DFL);
    pid_t parent = getpid();
    child = fork();
    CHECK(child >= 0);
    if (!child) {
        usleep(30000);
        CHECK(kill(parent, SIGUSR2) == 0);
        usleep(30000);
        CHECK(send(tx, "y", 1, 0) == 1);
        _exit(0);
    }
    CHECK(recv(rx, &ch, 1, 0) == 1 && ch == 'y');
    join(child);
    CHECK(sigaction(SIGUSR2, &old, NULL) == 0);
    close(done[0]);
    close(done[1]);
    close(tx);
    close(rx);
    if (type == SOCK_STREAM) close(listener);
}

static unsigned char pattern(size_t i) {
    return (unsigned char)(i * 37 + i / 4096);
}

static void tcp(void) {
    const size_t total = 2 * 1024 * 1024;
    struct sockaddr_in addr = local(31403);
    int refused = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(refused >= 0);
    CHECK(connect(refused, (void *)&addr, sizeof addr) == -1 && errno == ECONNREFUSED);
    close(refused);
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    int tx = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(listener >= 0 && tx >= 0);
    CHECK(bind(listener, (void *)&addr, sizeof addr) == 0);
    CHECK(listen(listener, 4) == 0);
    CHECK(connect(tx, (void *)&addr, sizeof addr) == 0);
    int rx = accept(listener, NULL, NULL);
    CHECK(rx >= 0);
    close(listener);
    pid_t pid = fork();
    CHECK(pid >= 0);
    static unsigned char buf[65536];
    if (!pid) {
        close(tx);
        usleep(50000);
        size_t pos = 0;
        while (pos < total) {
            ssize_t n = read(rx, buf, 8191);
            CHECK(n > 0 && (size_t)n <= total - pos);
            for (ssize_t i = 0; i < n; i++) CHECK(buf[i] == pattern(pos+i));
            pos += n;
        }
        CHECK(write(rx, "ok", 2) == 2);
        CHECK(read(rx, buf, 1) == 1 && buf[0] == 'a');
        close(rx);
        _exit(0);
    }
    close(rx);
    for (size_t pos = 0; pos < total;) {
        size_t len = total - pos < sizeof buf ? total - pos : sizeof buf;
        for (size_t i = 0; i < len; i++) buf[i] = pattern(pos+i);
        ssize_t n = write(tx, buf, len);
        CHECK(n > 0 && (size_t)n <= len);
        pos += n;
    }
    CHECK(read(tx, buf, 1) == 1 && buf[0] == 'o');
    CHECK(read(tx, buf, 1) == 1 && buf[0] == 'k');
    CHECK(write(tx, "a", 1) == 1);
    join(pid);
    close(tx);
    puts("TCP backpressure PASS");
}

int main(void) {
    setbuf(stdout, NULL);
    alarm(60);
    udp();
    udp_capacity();
    udp_parallel();
    interrupted_recv(SOCK_DGRAM, 31700);
    interrupted_recv(SOCK_STREAM, 31701);
    puts("recv signal PASS");
    tcp();
    return 0;
}
