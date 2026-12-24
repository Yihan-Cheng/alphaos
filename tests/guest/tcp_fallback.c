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
#define CHECK(x) do { if (!(x)) {printf("TCP FALLBACK FAIL line %d errno %d\n",__LINE__,errno); exit(1);} } while (0)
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
int main(void) {
    alarm(45);
    struct sockaddr_in addr = {.sin_family=AF_INET,.sin_port=htons(39132),.sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int l=socket(AF_INET,SOCK_STREAM,0), a=socket(AF_INET,SOCK_STREAM,0);
    CHECK(l>=0 && a>=0 && !bind(l,(void*)&addr,sizeof addr) && !listen(l,2));
    CHECK(!connect(a,(void*)&addr,sizeof addr));
    int b=accept(l,NULL,NULL);
    CHECK(b>=0);
    unsigned char *p=area(MAP_PRIVATE), *q=area(MAP_PRIVATE);
    // A writable shared mapping must never be replaced by a private
    // queue page. Check the second alias in both transfer directions.
    unsigned char *shared=area(MAP_SHARED);
    int fds[2];
    CHECK(!pipe(fds));
    pid_t child=fork();
    CHECK(child>=0);
    if (!child) {
        close(fds[1]);
        char cmd;
        CHECK(read(fds[0],&cmd,1)==1 && cmd=='R');
        expect(shared,0x77);
        CHECK(read(b,q,N)==N);
        expect(q,0x55);
        memset(q,0x3e,N);
        CHECK(write(b,q,N)==N);
        memset(q,0x19,N);
        CHECK(read(fds[0],&cmd,1)==1 && cmd=='F');
        expect(shared,0x3e);
        _exit(0);
    }
    close(fds[0]);
    CHECK(write(a,shared,N)==N);
    memset(shared,0x77,N);
    CHECK(write(fds[1],"R",1)==1);
    CHECK(read(a,shared,N)==N);
    expect(shared,0x3e);
    CHECK(write(fds[1],"F",1)==1);
    int status;
    CHECK(waitpid(child,&status,0)==child && status==0);
    // Mix page and byte paths with a displaced source and destination.
    CHECK(write(a,p+1,N-1)==N-1);
    memset(p,0x99,N);
    CHECK(read(b,q+1,N-1)==N-1);
    expect(q,0x55);
    CHECK(!munmap(shared,N) && !munmap(p,N) && !munmap(q,N));
    close(fds[1]); close(a); close(b); close(l);
    puts("TCP FALLBACK PASS shared alias, cross-process snapshot and unaligned I/O");
    return 0;
}
