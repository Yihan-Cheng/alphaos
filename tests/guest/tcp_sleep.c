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
#include <sys/time.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("TCP SLEEP FAIL line %d errno %d\n",__LINE__,errno); exit(1); } } while (0)
enum { PAGE = 4096, LIMIT = 1024 * 1024 };
static unsigned char block[PAGE];
static volatile sig_atomic_t caught;
static void on_alarm(int sig) { caught = sig; }

struct request {
    int fd;
    void *src;     // NULL selects recv
    atomic_int started;
    ssize_t result;
    int error;
};

static void *run(void *arg) {
    struct request *r = arg;
    char byte;
    atomic_store(&r->started, 1);
    r->result = r->src ? send(r->fd, r->src, PAGE, MSG_NOSIGNAL)
                       : recv(r->fd, &byte, 1, 0);
    r->error = errno;
    return NULL;
}

static pthread_t start(struct request *r) {
    pthread_t t;
    CHECK(!pthread_create(&t, NULL, run, r));
    while (!atomic_load(&r->started)) usleep(100);
    usleep(5000);
    return t;
}

int main(void) {
    alarm(15);
    signal(SIGPIPE, SIG_IGN);
    struct sockaddr_in addr = {.sin_family=AF_INET, .sin_port=htons(39216),
                               .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int l = socket(AF_INET,SOCK_STREAM,0), c = socket(AF_INET,SOCK_STREAM,0);
    CHECK(l>=0 && c>=0 && !bind(l,(void*)&addr,sizeof addr) && !listen(l,2));
    CHECK(!connect(c,(void*)&addr,sizeof addr));
    int peer = accept(l,NULL,NULL);
    CHECK(peer>=0 && !close(l));
    char byte;
    CHECK(recv(c,&byte,1,MSG_DONTWAIT)==-1 && errno==EAGAIN);
    CHECK(send(peer,"x",1,0)==1 && recv(c,&byte,1,MSG_DONTWAIT)==1 && byte=='x');

    memset(block,0x58,PAGE);
    for (int n=0; n<LIMIT; n+=PAGE) CHECK(send(c,block,PAGE,0)==PAGE);
    CHECK(send(c,block,1,MSG_DONTWAIT)==-1 && errno==EAGAIN);
    // The receiver stays idle. Only the timer can break this send.
    struct sigaction sa = {.sa_handler=on_alarm};
    sigemptyset(&sa.sa_mask);
    CHECK(!sigaction(SIGALRM,&sa,NULL));
    struct itimerval timer = {.it_value={0,20000}};
    CHECK(!setitimer(ITIMER_REAL,&timer,NULL));
    CHECK(send(c,block,PAGE,MSG_NOSIGNAL)==-1 && errno==EINTR && caught==SIGALRM);
    signal(SIGALRM,SIG_DFL);
    alarm(15);

    // Invalidate the pending writer's page before the reader makes space.
    // An invalid write must neither consume the freed space nor panic.
    void *p = mmap(NULL,PAGE,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(p!=MAP_FAILED);
    memset(p,0x33,PAGE);
    struct request retry = {.fd=c, .src=p};
    pthread_t t = start(&retry);
    CHECK(!mprotect(p,PAGE,PROT_NONE));
    unsigned char buf[PAGE];
    CHECK(recv(peer,buf,PAGE,0)==PAGE && !memcmp(buf,block,PAGE));
    CHECK(!pthread_join(t,NULL) && retry.result==-1 && retry.error==EFAULT);
    CHECK(!munmap(p,PAGE));
    CHECK(send(c,block,PAGE,MSG_DONTWAIT)==PAGE);

    // Shut down the sleeping thread's endpoint via a duplicate descriptor.
    int alias = dup(c);
    CHECK(alias>=0);
    struct request reader = {.fd=c};
    t = start(&reader);
    CHECK(!shutdown(alias,SHUT_RD));
    CHECK(!pthread_join(t,NULL) && reader.result==0);
    CHECK(recv(c,&byte,1,MSG_DONTWAIT)==0);
    struct request writer = {.fd=c, .src=block};
    t = start(&writer);
    CHECK(!shutdown(alias,SHUT_WR));
    CHECK(!pthread_join(t,NULL) && writer.result==-1 && writer.error==EPIPE);

    // A full megabyte accepted before shutdown must precede peer EOF.
    for (int n=0; n<LIMIT; n+=PAGE)
        CHECK(recv(peer,buf,PAGE,0)==PAGE && !memcmp(buf,block,PAGE));
    CHECK(recv(peer,&byte,1,MSG_DONTWAIT)==0);
    CHECK(!close(alias) && !close(c) && !close(peer));
    puts("TCP SLEEP PASS DONTWAIT, blocked send EINTR/EFAULT, local shutdown EOF/EPIPE, peer drain");
    return 0;
}
