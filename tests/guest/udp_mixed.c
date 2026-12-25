#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <unistd.h>

static unsigned id;
#define CHECK(x) do { if (!(x)) { printf("MIX FAIL line=%d id=%u errno=%d %s\n",__LINE__,id,errno,#x); exit(1); } } while (0)
enum { MAX=65536, RX_PORT=39831, TX_PORT=39832, TCP_PORT=39834 };
static int rx, tx[2];
static unsigned char *src, *dst;
static struct sockaddr_in local(unsigned port) {
    struct sockaddr_in a={.sin_family=AF_INET,.sin_addr.s_addr=htonl(INADDR_LOOPBACK),.sin_port=htons(port)};
    return a;
}
static unsigned char sample(unsigned seed,unsigned pos) {
    return (unsigned char)(seed * 23u + (seed>>8)*29u + pos*13u + (pos>>8)*17u);
}
static int bound(int type,unsigned port) {
    int fd=socket(AF_INET,type,0);
    struct sockaddr_in a=local(port);
    CHECK(fd>=0 && !bind(fd,(void*)&a,sizeof a));
    return fd;
}
static void put(unsigned seq, int n) {
    id=seq;
    unsigned char *p=src+(n<4096 && (seq&2)?1:0);
    for(int j=0;j<n;j++) p[j]=sample(seq,j);
    CHECK(send(tx[seq&1],p,n,0)==n);
    // Overwrite the source after publication, including protected page bodies.
    memset(p,0x93,n);
}
static void get(unsigned seq,int n,int cap,int fault) {
    id=seq;
    struct pollfd f={.fd=rx,.events=POLLIN};
    CHECK(poll(&f,1,0)==1 && (f.revents&POLLIN));
    if(fault && n) CHECK(recv(rx,(void*)-1,cap,0)==-1 && errno==EFAULT);
    int size=n<cap?n:cap;
    unsigned char *p=dst+(n<4096 && (seq&4)?1:0);
    p[-1]=0x54; p[size]=0x39;
    if(n>0 && n<4096 && (seq&1)) {
        struct sockaddr_in from={0};
        socklen_t len=sizeof from;
        CHECK(recvfrom(rx,p,cap,0,(void*)&from,&len)==size);
        CHECK(len==sizeof from && from.sin_family==AF_INET && from.sin_addr.s_addr==htonl(INADDR_LOOPBACK));
        CHECK(ntohs(from.sin_port)==TX_PORT+(seq&1));
    } else CHECK(recv(rx,p,cap,0)==size);
    CHECK(p[-1]==0x54 && p[size]==0x39);
    for(int j=0;j<size;j++) CHECK(p[j]==sample(seq,j));
}
static void empty(void) {
    struct pollfd f={.fd=rx,.events=POLLIN};
    CHECK(poll(&f,1,0)==0);
    CHECK(recv(rx,dst,128,0)==-1 && errno==EAGAIN);
}
static int medium(unsigned i) {
    const int lengths[]={65,73,511,512,513,1007,1024,1025,1460,2047,2048};
    return lengths[i%(sizeof lengths/sizeof *lengths)];
}
static void mixed(void) {
    rx=bound(SOCK_DGRAM,RX_PORT);
    struct sockaddr_in a=local(RX_PORT);
    CHECK(!fcntl(rx,F_SETFL,O_NONBLOCK));
    for(int j=0;j<2;j++) {
        tx[j]=bound(SOCK_DGRAM,TX_PORT+j);
        CHECK(!connect(tx[j],(void*)&a,sizeof a));
    }
    // Leave the queue nonempty while wrapping it repeatedly. Then overflow
    // into the general FIFO, make room, and append behind that FIFO.
    unsigned in=0,out=0;
    put(in++,0);
    for(int j=0;j<64;j++,in++) put(in,medium(in));
    get(out++,0,MAX,0);
    for(int round=0;round<7;round++) {
        for(int j=0;j<47;j++,out++) get(out,medium(out),out%7?MAX:37,j==0);
        for(int j=0;j<47;j++,in++) put(in,medium(in));
    }
    for(int j=0;j<9;j++,in++) put(in,medium(in));
    for(int j=0;j<51;j++,out++) get(out,medium(out),MAX,j==7);
    for(int j=0;j<20;j++,in++) put(in,medium(in));
    while(out<in) { get(out,medium(out),MAX,0); out++; }
    empty();
    const int lens[]={64,65,1024,2048,5*4096,65507,0,16,2049,89,63,1};
    for(int round=0;round<4;round++) {
        for(unsigned j=0;j<sizeof lens/sizeof *lens;j++) put(in++,lens[j]);
        for(unsigned j=0;j<sizeof lens/sizeof *lens;j++) {
            get(out++,lens[j],round==1?31:MAX,round==2);
        }
        empty();
    }
    // Both inbox caps independently drop excess packets. The next packet
    // after draining must be visible again.
    for(unsigned j=0;j<513;j++) put(j,65);
    for(unsigned j=0;j<512;j++) get(j,65,65,0);
    empty();
    for(unsigned j=0;j<32;j++) put(j,16384);
    put(32,1);
    for(unsigned j=0;j<32;j++) get(j,16384,MAX,0);
    empty();
    put(700,1536); get(700,1536,MAX,1); empty();
    put(701,0); put(702,1111); put(703,61317);
    CHECK(!close(rx) && !close(tx[0]) && !close(tx[1]));
    puts("MIX UDP PASS FIFO, wrap, mixed sources, truncation, EFAULT, snapshot, limits, close");
}
static void streams(int reader,int writer) {
    unsigned in=0,out=0;
    for(int j=0;j<MAX;j++) src[j]=sample(111,j);
    const int chunks[]={1,2,4,8,16,24,32,40,48,56,64,65,127,257,513,1024,1025};
    for(unsigned i=0;i<sizeof chunks/sizeof *chunks;i++) {
        int n=chunks[i];
        for(int off=0;off<2;off++) {
            dst[off+n]=0xb3;
            CHECK(write(writer,src+off,n)==n && read(reader,dst+off,n)==n);
            CHECK(!memcmp(src+off,dst+off,n) && dst[off+n]==0xb3);
        }
    }
    // Keep 37 bytes unread so that neither ring resets to offset zero.
    CHECK(write(writer,src,37)==37); in=37;
    for(unsigned j=0;j<50;j++) {
        unsigned n=997+j%43;
        CHECK(write(writer,src+in,n)==n); in+=n;
        unsigned done=0;
        while(done<n) {
            unsigned req=n-done>256?256:n-done;
            ssize_t got=read(reader,dst+out,req);
            CHECK(got>0 && got<=req);
            done+=got; out+=got;
        }
    }
    CHECK(read(reader,dst+out,37)==37 && !memcmp(src,dst,in));
    CHECK(!close(writer) && !close(reader));
}
int main(void) {
    alarm(24);
    src=mmap(NULL,4*MAX,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(src!=MAP_FAILED);
    dst=src+2*MAX;
    mixed();
    int p[2]; CHECK(!pipe(p)); streams(p[0],p[1]);
    struct sockaddr_in a=local(TCP_PORT);
    int listener=bound(SOCK_STREAM,TCP_PORT),client=socket(AF_INET,SOCK_STREAM,0);
    CHECK(client>=0 && !listen(listener,2) && !connect(client,(void*)&a,sizeof a));
    int server=accept(listener,NULL,NULL); CHECK(server>=0 && !close(listener));
    streams(server,client);
    CHECK(!munmap(src,4*MAX));
    puts("MIX STREAM PASS aligned and unaligned, partial reads, nonempty TCP and pipe wrap");
    return 0;
}
