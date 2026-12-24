#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <arpa/inet.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>
#include <string.h>
#include <errno.h>
#include <stdlib.h>
#define CHECK(x) do { if (!(x)) {printf("FILE STREAM FAIL line %d errno %d\n",__LINE__,errno); exit(1);} } while (0)
enum { N=128*1024 };
static unsigned char expected[N];
static void verify(const unsigned char *p,int c) {
    memset(expected,c,N);
    CHECK(!memcmp(p,expected,N));
}
int main(void) {
    alarm(40);
    struct sockaddr_in addr={.sin_family=AF_INET,.sin_port=htons(39146),.sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int server=socket(AF_INET,SOCK_STREAM,0),a=socket(AF_INET,SOCK_STREAM,0);
    CHECK(server>=0 && a>=0 && !bind(server,(void*)&addr,sizeof(addr)) && !listen(server,1));
    CHECK(!connect(a,(void*)&addr,sizeof(addr)));
    int b=accept(server,NULL,NULL);
    CHECK(b>=0);
    char name[]="/var/tmp/net-XXXXXX";
    int f=mkstemp(name);
    CHECK(f>=0 && !unlink(name) && !ftruncate(f,N));
    unsigned char *p=mmap(NULL,N,PROT_READ|PROT_WRITE,MAP_PRIVATE,f,0);
    unsigned char *q=mmap(NULL,N,PROT_READ|PROT_WRITE,MAP_PRIVATE,f,0);
    unsigned char *s=mmap(NULL,N,PROT_READ|PROT_WRITE,MAP_SHARED,f,0);
    CHECK(p!=MAP_FAILED && q!=MAP_FAILED && s!=MAP_FAILED);
    memset(s,0x3b,N);
    verify(p,0x3b);
    memset(q,0x1f,N);
    // File-cache pages may change after the syscall, including after fork.
    int status,pid=fork();
    CHECK(pid>=0);
    if (!pid) {
        CHECK(write(a,p,N)==N);
        _exit(0);
    }
    CHECK(waitpid(pid,&status,0)==pid && status==0);
    memset(s,0x4d,N);
    CHECK(read(b,q,N)==N);
    verify(q,0x3b);
    verify(s,0x4d);
    memset(p,0x53,N);
    memset(q,0x11,N);
    for(int i=0;i<64;i++) {
        CHECK(write(a,p,N)==N && read(b,q,N)==N);
        verify(q,0x53);
    }
    CHECK(write(a,p,N)==N);
    memset(p,0x7f,N);
    memset(s,0x6a,N);
    CHECK(read(b,q,N)==N);
    verify(q,0x53);
    verify(p,0x7f);
    memset(q,0x0b,N);
    verify(s,0x6a);
    CHECK(pread(f,expected,N,0)==N);
    for (int i=0;i<N;i++) CHECK(expected[i]==0x6a);
    CHECK(!close(f) && !munmap(p,N) && !munmap(q,N) && !munmap(s,N));
    CHECK(!close(a) && !close(b) && !close(server));
    puts("FILE STREAM PASS private copy, shared alias, fork, repeated receives and underlying file");
    return 0;
}
