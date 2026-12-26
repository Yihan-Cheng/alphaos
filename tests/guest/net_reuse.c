#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

/* Loopback snapshot regression. The sender always reuses a single
 * address, including across a fork and a page-table protection change. */
#define CHECK(x) do { if (!(x)) { dprintf(1, "NET REUSE FAIL line %d errno %d\n", __LINE__, errno); _exit(1); } } while (0)
enum { P = 4096, N = 32*P, D = 16*P-41, MID = 7*P+87 };
static unsigned char *tx, *rx, original[N], expected[N];

static unsigned char *area(void) {
    unsigned char *p = mmap(NULL,N,PROT_READ|PROT_WRITE,MAP_ANONYMOUS|MAP_PRIVATE,-1,0);
    CHECK(p != MAP_FAILED);
    memset(p,0x6a,N);
    return p;
}

static void pair(int type, int *out, int *in) {
    struct sockaddr_in a = { .sin_family = AF_INET, .sin_port = htons(type==SOCK_STREAM ? 39334 : 39335),
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    int s = socket(AF_INET,type,0);
    *out = socket(AF_INET,type,0);
    CHECK(s>=0 && *out>=0 && !bind(s,(void*)&a,sizeof a));
    if(type==SOCK_STREAM) CHECK(!listen(s,2));
    CHECK(!connect(*out,(void*)&a,sizeof a));
    if(type==SOCK_STREAM) {
        *in = accept(s,NULL,NULL);
        CHECK(*in>=0 && !close(s));
    } else *in=s;
}

static void read_exact(int fd, unsigned char *dst, int len) {
    while(len) {
        ssize_t n=read(fd,dst,len);
        CHECK(n>0 && n<=len);
        dst+=n;
        len-=n;
    }
}

static void stream(void) {
    int w,r;
    pair(SOCK_STREAM,&w,&r);
    memcpy(tx,original,N);
    for(int i=0;i<4;i++) CHECK(write(w,tx,N)==N);
    read_exact(r,rx,N);
    CHECK(!memcmp(rx,original,N));
    rx[MID]^=1;
    CHECK(tx[MID]==original[MID]);
    read_exact(r,rx,N);
    CHECK(!memcmp(rx,original,N));
    /* A short read crosses the repeated-block boundary. Append another
     * identical block with the first still partially consumed. */
    read_exact(r,rx,19);
    CHECK(!memcmp(rx,original,19));
    CHECK(write(w,tx,N)==N);
    read_exact(r,rx,N);
    CHECK(!memcmp(rx,original+19,N-19) && !memcmp(rx+N-19,original,19));
    tx[MID]^=7;
    CHECK(write(w,tx,N)==N && write(w,"end",3)==3);
    read_exact(r,rx,N-19);
    CHECK(!memcmp(rx,original+19,N-19));
    read_exact(r,rx,N);
    CHECK(!memcmp(rx,original,N));
    read_exact(r,rx,N);
    CHECK(!memcmp(rx,tx,N));
    read_exact(r,rx,3);
    CHECK(!memcmp(rx,"end",3));

    /* A failed permission check cannot consume the protected prefix. */
    for(int j=0;j<2;j++) CHECK(send(w,tx,N,0)==N);
    CHECK(!mprotect(rx+7*P,P,PROT_NONE));
    CHECK(recv(r,rx,N,0)==-1 && errno==EFAULT);
    CHECK(!mprotect(rx+7*P,P,PROT_READ|PROT_WRITE));
    CHECK(!mprotect(tx+7*P,P,PROT_NONE));
    CHECK(send(w,tx,N,0)==-1 && errno==EFAULT);
    CHECK(!mprotect(tx+7*P,P,PROT_READ|PROT_WRITE));
    for(int j=0;j<2;j++) {
        read_exact(r,rx,N);
        CHECK(!memcmp(rx,tx,N));
    }
    CHECK(!shutdown(w,SHUT_WR) && !read(r,rx,1));
    CHECK(!close(r) && !close(w));
    puts("NET REUSE TCP PASS repeated prefix, short read, changed page, mixed tail, access faults");
}

static void datagrams(void) {
    int w,r,status;
    pair(SOCK_DGRAM,&w,&r);
    CHECK(write(w,"x",1)==1 && read(r,rx,1)==1);
    // Exercise drained queues with a reused body, then overwrite one page.
    memcpy(tx,original,N);
    for (int j=0;j<16;j++) {
        tx[0]=j;
        tx[D-1]=j*3;
        if(j==9) tx[MID]^=35;
        if(j==12) rx[MID]^=0xee;
        CHECK(send(w,tx,D,0)==D);
        CHECK(recv(r,rx,D,0)==D && !memcmp(tx,rx,D));
    }
    // Share the same source page across datagrams with different
    // logical tails. A receive must not expose or overwrite the suffix.
    memcpy(tx,original,N);
    const int lens[]={12*P+1,13*P-1,12*P+13,13*P,12*P+500,12*P+1537};
    for(int j=0;j<6;j++) CHECK(send(w,tx,lens[j],0)==lens[j]);
    memset(tx+12*P,0xad,P);
    for(int j=0;j<6;j++) {
        int n=lens[j];
        memset(rx+12*P,0x5c,P);
        CHECK(recv(r,rx,N,0)==n && !memcmp(rx,original,n));
        for(int k=n;k<13*P;k++) CHECK(rx[k]==0x5c);
    }
    struct sockaddr_in port={0};
    socklen_t plen=sizeof port;
    CHECK(!getsockname(w,(void*)&port,&plen));
    pid_t child=fork();
    CHECK(child>=0);
    if(!child) {
        usleep(4000);
        CHECK(send(w,"addr",4,0)==4);
        usleep(4000);
        CHECK(send(w,"short",5,0)==5);
        memcpy(tx,original,N);
        for(int i=0;i<7;i++) {
            tx[0]=i;
            tx[D-1]=0xe1+i;
            if(i==4) tx[MID]^=3;
            CHECK(send(w,tx,D,0)==D);
        }
        memset(tx,0xbd,N);
        CHECK(!munmap(tx,N));
        _exit(0);
    }
    struct sockaddr_in peer={0};
    socklen_t sz=sizeof peer;
    CHECK(recvfrom(r,rx,64,0,(void*)&peer,&sz)==4 && !memcmp(rx,"addr",4));
    CHECK(sz==sizeof peer && peer.sin_family==AF_INET && port.sin_port==peer.sin_port);
    memset(&peer,0x55,sizeof peer);
    sz=4;
    CHECK(recvfrom(r,rx,64,0,(void*)&peer,&sz)==5 && !memcmp(rx,"short",5));
    CHECK(sz==sizeof peer && port.sin_port==peer.sin_port && peer.sin_addr.s_addr==0x55555555);
    CHECK(waitpid(child,&status,0)==child && !status);
    memcpy(expected,original,D);
    for(int i=0;i<7;i++) {
        expected[0]=i;
        expected[D-1]=0xe1+i;
        if(i==4) expected[MID]^=3;
        int size=i==3 ? D-4237 : D;
        rx[size]=0xac;
        CHECK(recv(r,rx,size,0)==size && rx[size]==0xac);
        CHECK(!memcmp(rx,expected,size));
        if(i==1 || i==5) rx[MID]^=0x6d;
    }
    CHECK(recv(r,rx,D,MSG_DONTWAIT)==-1 && errno==EAGAIN);
    CHECK(!close(w) && !close(r));
    puts("NET REUSE UDP PASS private edges, drained reuse, changed body, recvfrom, truncation, fork, producer exit");
}

// Keep the same virtual addresses and alternate the ports, file
// descriptors and output sizes. Invalidating a mapping or replacing a
// descriptor must end any task-local fast path before the next packet.
static void bursts(void) {
    int out[2], in[2];
    struct sockaddr_in a={.sin_family=AF_INET,.sin_addr.s_addr=htonl(INADDR_LOOPBACK)}, src;
    for(int j=0;j<2;j++) {
        in[j]=socket(AF_INET,SOCK_DGRAM,0);
        out[j]=socket(AF_INET,SOCK_DGRAM,0);
        CHECK(in[j]>=0 && out[j]>=0);
        a.sin_port=htons(39731+j);
        CHECK(!bind(in[j],(void*)&a,sizeof a));
        a.sin_port=htons(39733+j);
        CHECK(!bind(out[j],(void*)&a,sizeof a));
    }
    for(int j=0;j<128;j++) {
        int t=(j/9)&1, r=(j/13)&1;
        a.sin_port=htons(39731+r);
        tx[0]=j; tx[1007]=j^99;
        CHECK(sendto(out[t],tx,1008,0,(void*)&a,sizeof a)==1008);
        memset(&src,0x55,sizeof src);
        socklen_t len=j%2 ? 4 : sizeof src;
        CHECK(recvfrom(in[r],rx,1008,0,(void*)&src,&len)==1008);
        CHECK(len==sizeof src && src.sin_port==htons(39733+t));
        CHECK(src.sin_addr.s_addr==(j%2?0x55555555:htonl(INADDR_LOOPBACK)));
        CHECK(rx[0]==j && rx[1007]==(j^99));
    }
    CHECK(dup2(out[0],out[1])==out[1]);
    a.sin_port=htons(39731);
    CHECK(sendto(out[1],tx,1008,0,(void*)&a,sizeof a)==1008);
    CHECK(!mprotect(rx,P,PROT_READ));
    CHECK(recv(in[0],rx,1008,0)<0 && errno==EFAULT);
    CHECK(!mprotect(rx,P,PROT_READ|PROT_WRITE));
    socklen_t len=sizeof src;
    CHECK(recvfrom(in[0],rx,1008,MSG_DONTWAIT,(void*)&src,&len)==1008);
    CHECK(src.sin_port==htons(39733) && !memcmp(tx,rx,1008));
    for(int j=0;j<2;j++) CHECK(!close(out[j]) && !close(in[j]));
    puts("NET REUSE BURST PASS ports, socklen, aliases, protection change and fd replacement");
}

int main(void) {
    alarm(20);
    for(int i=0;i<N;i++) original[i]=i*13u+(i>>9)*7u;
    tx=area(); rx=area();
    stream();
    // Fresh contiguous ranges avoid VMA splits left by the TCP mprotect test.
    CHECK(!munmap(tx,N) && !munmap(rx,N));
    tx=area(); rx=area();
    datagrams();
    bursts();
    CHECK(!munmap(tx,N) && !munmap(rx,N));
    puts("NET REUSE ALL PASSED");
    return 0;
}
