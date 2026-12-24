#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) {printf("TCP PAGES FAIL line %d errno %d\n",__LINE__,errno); exit(1);} } while (0)
enum { N = 128*1024 };
static unsigned char *area(int mode) {
    unsigned char *p = mmap(NULL, N, PROT_READ|PROT_WRITE, MAP_ANONYMOUS|mode, -1, 0);
    CHECK(p != MAP_FAILED);
    memset(p, 0x55, N);
    return p;
}
static void expect(unsigned char *p, int value) {
    for (int i=0;i<N;i++) CHECK(p[i] == value);
}
static long ns(void) {
    struct timespec t;
    CHECK(!clock_gettime(CLOCK_MONOTONIC, &t));
    return t.tv_sec*1000000000L+t.tv_nsec;
}
int main(void) {
    alarm(45);
    struct sockaddr_in addr = {.sin_family=AF_INET,.sin_port=htons(39132),.sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int l=socket(AF_INET,SOCK_STREAM,0), a=socket(AF_INET,SOCK_STREAM,0);
    CHECK(l>=0 && a>=0 && !bind(l,(void*)&addr,sizeof addr) && !listen(l,2));
    CHECK(!connect(a,(void*)&addr,sizeof addr));
    int b=accept(l,NULL,NULL);
    CHECK(b>=0);
    unsigned char *p=area(MAP_PRIVATE), *q=area(MAP_PRIVATE);
    // Send must snapshot the original bytes. Receiver writes must not
    // change either later queued data or the sender's live mapping.
    CHECK(write(a,p,N)==N && write(a,p,N)==N);
    memset(p,0x66,N);
    CHECK(read(b,q,N)==N);
    expect(q,0x55);
    memset(q,0x77,N);
    expect(p,0x66);
    CHECK(read(b,q,N)==N);
    expect(q,0x55);
    CHECK(write(a,p,N)==N && write(a,"TAIL",4)==4);
    CHECK(read(b,q,7)==7 && read(b,q+7,N-7)==N-7);
    expect(q,0x66);
    char tail[4];
    CHECK(read(b,tail,4)==4 && !memcmp(tail,"TAIL",4));
    CHECK(write(a,p,N)==N && read(b,q,N)==N);
    int fd[2];
    CHECK(!pipe(fd) && write(fd[1],"x",1)==1 && read(fd[0],q,1)==1);
    CHECK(*q=='x' && *p==0x66);
    close(fd[0]); close(fd[1]);
    CHECK(write(a,p,N)==N);
    CHECK(!mprotect(p,N,PROT_READ) && !mprotect(p,N,PROT_READ|PROT_WRITE));
    p[4096]=0xff;
    CHECK(read(b,q,N)==N);
    expect(q,0x66);
    CHECK(!munmap(p,N));
    p=area(MAP_PRIVATE);
    CHECK(write(a,p,N)==N);
    CHECK(!munmap(p,N));
    CHECK(read(b,q,N)==N);
    expect(q,0x55);
    p=area(MAP_PRIVATE);
    memset(p,0x93,N);
    long start=ns();
    for (int i=0;i<256;i++) {
        CHECK(write(a,p,N)==N && read(b,q,N)==N);
        CHECK(q[i*379]==0x93);
    }
    printf("TCP PAGES 32 MiB elapsed %ld ns\n",ns()-start);
    expect(q,0x93);
    CHECK(write(a,p,N)==N);
    pid_t child=fork();
    CHECK(child>=0);
    if (!child) {
        memset(p,0xa2,N);
        expect(q,0x93);
        _exit(0);
    }
    int status;
    CHECK(waitpid(child,&status,0)==child && status==0);
    expect(p,0x93);
    CHECK(read(b,q,N)==N);
    expect(q,0x93);
    CHECK(!fcntl(a,F_SETFL,O_NONBLOCK));
    for (int i=0; i<8; ++i) {
        p[0]=i;
        CHECK(write(a,p,N)==N);
    }
    CHECK(write(a,p,N)==-1 && errno==EAGAIN);
    for (int i=0; i<8; ++i) {
        CHECK(read(b,q,N)==N && q[0]==i);
        q[0]=0x93;
        expect(q,0x93);
    }
    CHECK(!fcntl(a,F_SETFL,0));
    p[0]=0x93;
    CHECK(write(a,p,N)==N && !shutdown(a,SHUT_WR));
    CHECK(read(b,q,N)==N && read(b,q,N)==0);
    expect(q,0x93);
    CHECK(!munmap(p,N) && !munmap(q,N));
    close(a);close(b);close(l);
    puts("TCP PAGES PASS snapshot, COW, unmap, short read, mixed FIFO, fork, backpressure and EOF");
}
