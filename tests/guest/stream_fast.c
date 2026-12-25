#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("STREAM FAST FAIL line %d errno %d\n", __LINE__, errno); return 1; } } while (0)

struct waiter {
    int fd, hup;
    atomic_int started;
    int result;
    unsigned char byte;
};

static void *wait_on_socket(void *arg) {
    struct waiter *w = arg;
    atomic_store(&w->started, 1);
    if (w->hup) {
        struct pollfd p = {.fd=w->fd, .events=0};
        w->result = poll(&p, 1, 1500)==1 && (p.revents & POLLHUP);
    } else {
        w->result = recv(w->fd, &w->byte, 1, 0);
    }
    return NULL;
}

static int start_wait(pthread_t *t, struct waiter *w) {
    CHECK(!pthread_create(t, NULL, wait_on_socket, w));
    while (!atomic_load(&w->started)) usleep(100);
    usleep(5000);
    return 0;
}

static int shared_socket(int type, unsigned short port) {
    struct sockaddr_in a = {.sin_family=AF_INET, .sin_port=htons(port),
                            .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int s = socket(AF_INET, type, 0), tx = socket(AF_INET, type, 0);
    CHECK(s>=0 && tx>=0 && !bind(s,(void*)&a,sizeof a));
    if (type==SOCK_STREAM) CHECK(!listen(s,2));
    CHECK(!connect(tx,(void*)&a,sizeof a));
    int rx;
    if (type==SOCK_STREAM) {
        rx=accept(s,NULL,NULL);
        CHECK(rx>=0 && !close(s));
    } else {
        rx=s;
        struct sockaddr_in peer=a;
        socklen_t plen=sizeof peer;
        CHECK(!getsockname(tx,(void*)&peer,&plen));
        peer.sin_addr=a.sin_addr;
        CHECK(!connect(rx,(void*)&peer,sizeof peer));
    }

    unsigned char c;
    CHECK(recv(rx,&c,1,MSG_DONTWAIT)==-1 && errno==EAGAIN);
    CHECK(!(fcntl(rx,F_GETFL)&O_NONBLOCK));
    pthread_t t1,t2;
    struct waiter r1={.fd=rx}, r2={.fd=rx};
    CHECK(!start_wait(&t1,&r1) && !start_wait(&t2,&r2));
    CHECK(send(tx,"a",1,0)==1 && send(tx,"b",1,0)==1);
    CHECK(!pthread_join(t1,NULL) && !pthread_join(t2,NULL));
    CHECK(r1.result==1 && r2.result==1 && r1.byte+r2.byte=='a'+'b' && r1.byte!=r2.byte);

    // Data already pending must not mask a subsequent HUP-only wait.
    CHECK(send(tx,"z",1,0)==1);
    struct waiter h={.fd=rx,.hup=1};
    CHECK(!start_wait(&t1,&h));
    if (type==SOCK_STREAM) {
        CHECK(!shutdown(tx,SHUT_WR) && !shutdown(tx,SHUT_RD));
    } else {
        CHECK(!shutdown(rx,SHUT_WR));
        CHECK(send(rx,"x",1,MSG_NOSIGNAL)==-1 && errno==EPIPE);
        CHECK(!shutdown(rx,SHUT_RD));
        int other=socket(AF_INET,SOCK_DGRAM,0);
        CHECK(other>=0 && bind(other,(void*)&a,sizeof a)==-1 && errno==EADDRINUSE);
        CHECK(!close(other));
    }
    CHECK(!pthread_join(t1,NULL) && h.result==1);
    CHECK(recv(rx,&c,1,0)==1 && c=='z');
    CHECK(recv(rx,&c,1,0)==0);
    CHECK(!close(rx) && !close(tx));
    if (type==SOCK_DGRAM) {
        int next=socket(AF_INET,SOCK_DGRAM,0);
        CHECK(next>=0 && !bind(next,(void*)&a,sizeof a) && !close(next));
    }
    return 0;
}

int main(void) {
    alarm(15);
    signal(SIGPIPE, SIG_IGN);
    CHECK(!shared_socket(SOCK_DGRAM,39211) && !shared_socket(SOCK_STREAM,39212));
    enum { N = 65536 };
    unsigned char *src = mmap(NULL, 2*N, PROT_READ|PROT_WRITE,
                              MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    CHECK(src != MAP_FAILED);
    unsigned char *dst = src + N;
    struct sockaddr_in local = {.sin_family=AF_INET, .sin_port=htons(39210),
                                .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int tx = socket(AF_INET, SOCK_DGRAM, 0), rx = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(tx >= 0 && rx >= 0 && !bind(rx, (void*)&local, sizeof local));
    CHECK(!connect(tx, (void*)&local, sizeof local) && !fcntl(rx, F_SETFL, O_NONBLOCK));
    struct pollfd ready = {.fd=rx, .events=POLLIN};
    // The first item is held separately. A following page-backed packet
    // must never overtake it, even when we ask for a whole aligned buffer.
    const int sizes[] = {64, 61317, 0, 16, 2048, 65, 40000, 1};
    for (int round=0; round<4; ++round) {
        for (int i=0; i<8; ++i) {
            memset(src, i+10*round, sizes[i]);
            CHECK(send(tx, src, sizes[i], 0) == sizes[i]);
        }
        for (int i=0; i<8; ++i) {
            CHECK(poll(&ready, 1, 0)==1 && (ready.revents & POLLIN));
            int cap = (i==0 && round==2) ? 7 : N;
            int n = sizes[i] < cap ? sizes[i] : cap;
            memset(dst, 0xad, N);
            if (i==3) {
                struct sockaddr_in from;
                socklen_t len = sizeof from;
                CHECK(recvfrom(rx,dst,cap,0,(void*)&from,&len)==n);
                CHECK(len==sizeof from && from.sin_family==AF_INET &&
                      from.sin_addr.s_addr==local.sin_addr.s_addr && from.sin_port!=0);
            } else {
                CHECK(recv(rx,dst,cap,0)==n);
            }
            for (int j=0; j<n; ++j) CHECK(dst[j]==i+10*round);
            CHECK(dst[n]==0xad);
        }
        CHECK(recv(rx,dst,N,0)<0 && errno==EAGAIN);
        CHECK(send(tx,src,0,0)==0 && poll(&ready,1,0)==1 && recv(rx,dst,N,0)==0);
    }
    close(tx);
    close(rx);

    int fd[2];
    CHECK(pipe(fd)==0);
    for (int i=0; i<N; ++i) src[i]=(unsigned char)(i*17);
    const int chunks[] = {1, 4, 8, 17, 4096, 31, 2048, 4095};
    for (int i=0; i<8; ++i) {
        int n=chunks[i];
        CHECK(write(fd[1],src,n)==n && read(fd[0],dst+1,n)==n && !memcmp(src,dst+1,n));
    }
    CHECK(write(fd[1],src,4033)==4033 && read(fd[0],dst,4000)==4000);
    CHECK(write(fd[1],src+4033,4000)==4000 && read(fd[0],dst+4000,4033)==4033);
    CHECK(!memcmp(src,dst,8033));
    close(fd[0]);
    close(fd[1]);
    munmap(src, 2*N);
    puts("STREAM FAST PASS dual readers, HUP, DONTWAIT, bind lifetime, mixed UDP FIFO and pipe wrap");
    return 0;
}
