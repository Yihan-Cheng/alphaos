#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) { printf("SOCKET FAIL line %d errno %d\n",__LINE__,errno); return 1; } } while(0)
enum { N = 65536 };
int main(void) {
    alarm(10);
    struct sockaddr_in addr = {.sin_family=AF_INET, .sin_port=htons(39136),
                               .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int l=socket(AF_INET,SOCK_STREAM,0), a=socket(AF_INET,SOCK_STREAM,0);
    CHECK(l>=0 && a>=0 && !bind(l,(void*)&addr,sizeof addr) && !listen(l,2));
    CHECK(!connect(a,(void*)&addr,sizeof addr));
    int b=accept(l,NULL,NULL);
    CHECK(b>=0 && !fcntl(b,F_SETFL,O_NONBLOCK));
    unsigned char *p=mmap(NULL,4*N,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(p!=MAP_FAILED);
    unsigned char *q=p+N;
    memset(q,0x71,N);
    CHECK(recv(b,q,N,0)==-1 && errno==EAGAIN);
    CHECK(send(a,(void *)-1,10,0)==-1 && errno==EFAULT);
    CHECK(recv(b,q,N,0)==-1 && errno==EAGAIN);
    memset(p,0xda,N);
    CHECK(send(a,p,N,MSG_NOSIGNAL)==N);
    memset(p,0x52,N);
    CHECK(recv(b,(void *)-1,N,0)==-1 && errno==EFAULT);
    CHECK(recv(b,q,N,0)==N);
    for (int i=0;i<N;i++) CHECK(p[i]==0x52 && q[i]==0xda);
    CHECK(send(a,q,N,0)==N && send(a,"END",3,0)==3);
    memset(q,0x23,N);
    CHECK(recv(b,p+1,127,0)==127);
    CHECK(recv(b,p+128,N-127,0)==N-127);
    for (int i=0;i<N;i++) CHECK(p[i+1]==0xda);
    CHECK(recv(b,p,N,0)==3 && !memcmp(p,"END",3));
    CHECK(!shutdown(a,SHUT_WR) && recv(b,p,1,0)==0);
    close(a); close(b); close(l);
    int u=socket(AF_INET,SOCK_DGRAM,0), v=socket(AF_INET,SOCK_DGRAM,0);
    CHECK(u>=0 && v>=0 && !bind(v,(void*)&addr,sizeof addr));
    CHECK(!connect(u,(void*)&addr,sizeof addr));
    CHECK(send(u,"first",5,0)==5 && send(u,"after",5,0)==5);
    CHECK(recv(v,p,3,0)==3 && !memcmp(p,"fir",3));
    CHECK(recv(v,p,64,0)==5 && !memcmp(p,"after",5));
    CHECK(!munmap(p,4*N));
    close(u); close(v);
    puts("SOCKET PASS send/recv COW, short read, EFAULT, EAGAIN, shutdown and datagram truncation");
    return 0;
}
