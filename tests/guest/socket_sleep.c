#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("SOCKET SLEEP FAIL line %d errno %d\n", __LINE__, errno); exit(1); } } while (0)
enum { PAGE = 4096 };
static volatile sig_atomic_t caught;
static void on_alarm(int sig) { caught = sig; }

struct request {
    int fd;
    struct msghdr msg;
    atomic_int started;
    ssize_t result;
    int error;
};

static void *reader(void *arg) {
    struct request *r = arg;
    atomic_store(&r->started, 1);
    r->result = recvmsg(r->fd, &r->msg, 0);
    r->error = errno;
    return NULL;
}

static pthread_t start(struct request *r) {
    pthread_t t;
    CHECK(!pthread_create(&t, NULL, reader, r));
    while (!atomic_load(&r->started)) usleep(100);
    usleep(5000);
    return t;
}

int main(void) {
    alarm(15);
    int rx = socket(AF_INET, SOCK_DGRAM, 0), tx = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in to = {.sin_family=AF_INET, .sin_port=htons(39417),
                             .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    CHECK(rx >= 0 && tx >= 0 && !bind(rx, (void *)&to, sizeof to));
    char a[] = ".....", b[] = ".......";
    struct iovec iov[] = {{a + 1, 3}, {NULL, 0}, {b + 1, 5}};
    struct sockaddr_in from = {0};
    struct msghdr msg = {.msg_iov=iov, .msg_iovlen=3,
                         .msg_name=&from, .msg_namelen=sizeof from};
    CHECK(recvmsg(rx, &msg, MSG_DONTWAIT) == -1 && errno == EAGAIN);
    // First send has to auto-bind. The receiver must write exactly 3 + 4
    // bytes, skip the empty vector and leave both guard regions intact.
    CHECK(sendto(tx, "udpDATA", 7, 0, (void *)&to, sizeof to) == 7);
    CHECK(recvmsg(rx, &msg, 0) == 7);
    CHECK(!strcmp(a, ".udp.") && !strcmp(b, ".DATA.."));
    CHECK(msg.msg_namelen == sizeof from && from.sin_family == AF_INET &&
          from.sin_addr.s_addr == to.sin_addr.s_addr && from.sin_port != 0);
    CHECK(connect(tx, (void *)&to, sizeof to) == 0);

    // No packet can end this wait. The timer must deliver EINTR.
    struct sigaction sa = {.sa_handler=on_alarm};
    sigemptyset(&sa.sa_mask);
    CHECK(!sigaction(SIGALRM, &sa, NULL));
    struct itimerval timer = {.it_value={0, 20000}};
    CHECK(!setitimer(ITIMER_REAL, &timer, NULL));
    CHECK(recvmsg(rx, &msg, 0) == -1 && errno == EINTR && caught == SIGALRM);
    signal(SIGALRM, SIG_DFL);
    alarm(15);

    struct iovec *vec = mmap(NULL, PAGE, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    char *page = mmap(NULL, PAGE, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    CHECK(vec != MAP_FAILED && page != MAP_FAILED);
    memset(page, '.', 6);
    vec[0] = (struct iovec){page + 1, 4};
    // Removing access to the descriptor array must leave the imported
    // destinations intact. Removing access to a destination must fault.
    struct request imported = {.fd=rx, .msg={.msg_iov=vec, .msg_iovlen=1}};
    pthread_t t = start(&imported);
    CHECK(!mprotect(vec, PAGE, PROT_NONE));
    CHECK(send(tx, "live", 4, 0) == 4);
    CHECK(!pthread_join(t, NULL) && imported.result == 4);
    CHECK(!memcmp(page, ".live.", 6));
    CHECK(!mprotect(vec, PAGE, PROT_READ|PROT_WRITE));
    struct request invalid = {.fd=rx, .msg={.msg_iov=vec, .msg_iovlen=1}};
    t = start(&invalid);
    CHECK(!mprotect(page, PAGE, PROT_NONE));
    CHECK(send(tx, "drop", 4, 0) == 4);
    CHECK(!pthread_join(t, NULL) && invalid.result == -1 && invalid.error == EFAULT);
    CHECK(sendto(tx, page, 4, 0, (void *)&to, sizeof to) == -1 && errno == EFAULT);
    CHECK(!mprotect(page, PAGE, PROT_READ|PROT_WRITE) && !memcmp(page, ".live.", 6));

    struct msghdr too_many = {.msg_iov=vec, .msg_iovlen=1025};
    CHECK(syscall(SYS_recvmsg, rx, &too_many, MSG_DONTWAIT) == -1 && errno == EMSGSIZE);
    CHECK(recv(rx, a, sizeof a, MSG_DONTWAIT) == -1 && errno == EAGAIN);
    CHECK(send(tx, "ok", 2, 0) == 2 && recv(rx, a, sizeof a, 0) == 2 && !memcmp(a, "ok", 2));
    CHECK(!munmap(vec, PAGE) && !munmap(page, PAGE));
    CHECK(!close(tx) && !close(rx));
    puts("SOCKET SLEEP PASS UDP auto-bind, scatter guards, EINTR, saved iov, EFAULT, EMSGSIZE, retry");
    return 0;
}
