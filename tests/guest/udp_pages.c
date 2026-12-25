#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("UDP PAGE FAIL line %d errno %d\n", __LINE__, errno); return 1; } } while (0)
enum { N = 65536, LONG = 65495, P = 4096 };
static unsigned char sample(int id, int i) {
    return (unsigned char)(id * 11 + i / P * 73 + i * 7);
}
static void fill(unsigned char *p, int id, int n) {
    for (int i = 0; i < n; i++) p[i] = sample(id, i);
}
static int matches(unsigned char *p, int id, int n) {
    for (int i = 0; i < n; i++) if (p[i] != sample(id, i)) return 0;
    return 1;
}
int main(void) {
    alarm(15);
    struct sockaddr_in addr = {.sin_family=AF_INET, .sin_port=htons(39138),
                               .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int rx=socket(AF_INET, SOCK_DGRAM, 0), tx=socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(rx>=0 && tx>=0 && !bind(rx, (void*)&addr, sizeof addr));
    CHECK(!connect(tx, (void*)&addr, sizeof addr) && !fcntl(rx, F_SETFL, O_NONBLOCK));
    unsigned char *p=mmap(NULL,3*N,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    unsigned char *s=mmap(NULL,N,PROT_READ|PROT_WRITE,MAP_SHARED|MAP_ANONYMOUS,-1,0);
    CHECK(p!=MAP_FAILED && s!=MAP_FAILED);
    unsigned char *q=p+N;
    CHECK(write(tx,"warm",4)==4 && read(rx,q,4)==4 && !memcmp(q,"warm",4));
    memset(q,0xb7,N+1);
    for (int i=0;i<5;i++) {
        fill(p,i,LONG);
        CHECK(write(tx,p,LONG)==LONG);
    }
    memset(p,0x5a,N);
    CHECK(write(tx,"end",3)==3);
    for (int i=0;i<5;i++) {
        CHECK(read(rx,q,N)==LONG && matches(q,i,LONG));
        CHECK(q[LONG]==0xb7 && q[N]==0xb7 && p[P*3]==0x5a);
        q[3*P]=0x94;
    }
    CHECK(read(rx,q,3)==3 && !memcmp(q,"end",3));
    const int caps[]={P-3,P,P+23,15*P+8,LONG,N};
    for (int i=0;i<6;i++) {
        fill(p,i+10,LONG);
        int cap=caps[i], n=cap<LONG ? cap : LONG;
        memset(q,0xba,N+1);
        CHECK(write(tx,p,LONG)==LONG);
        p[P*3] ^= 0x3f;
        CHECK(recv(rx,q+1,cap,0)==n && matches(q+1,i+10,n));
        CHECK(q[0]==0xba && q[1+n]==0xba);
        CHECK(read(rx,q,N)<0 && errno==EAGAIN);
    }
    fill(p,77,6*P);
    CHECK(write(tx,p,6*P)==6*P);
    CHECK(read(rx,(void*)-1,N)<0 && errno==EFAULT);
    CHECK(read(rx,q,N)==6*P && matches(q,77,6*P));
    q[P+2]++;
    CHECK(matches(p,77,6*P));
    for (int i=0;i<21;i++) {
        int n=5*P+i*1501;
        fill(p,40+i,n);
        CHECK(send(tx,p,n,0)==n);
        p[P+3]++;
        CHECK(recv(rx,(void*)-1,N,0)<0 && errno==EFAULT);
        CHECK(recv(rx,q,N,0)==n && matches(q,40+i,n));
        CHECK(recv(rx,q,N,0)<0 && errno==EAGAIN);
    }
    fill(s,24,LONG);
    CHECK(write(tx,s,LONG)==LONG);
    memset(s,0x12,N);
    CHECK(read(rx,q,N)==LONG && matches(q,24,LONG));
    fill(p,28,LONG);
    CHECK(write(tx,p,LONG)==LONG && read(rx,s,N)==LONG && matches(s,28,LONG));
    CHECK(write(tx,p,LONG)==LONG && !close(rx) && !close(tx));
    memset(p,0xba,N);
    CHECK(!munmap(p,N*3) && !munmap(s,N));
    puts("UDP PAGE PASS queued COW, truncation, edges, EFAULT, shared fallback, close");
    return 0;
}
