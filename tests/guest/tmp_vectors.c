#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/uio.h>
#include <unistd.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <errno.h>
#define CHECK(x) do { if (!(x)) {dprintf(1, "TMP VECTORS FAIL at %d errno=%d\n",__LINE__,errno); return 1;} } while(0)
enum { P=4096, N=6*P };
static unsigned char data[N], dst[2*P] __attribute__((aligned(P)));
static struct iovec v[2] __attribute__((aligned(P)));
int main(void) {
    const char *path="/var/tmp/vector-cache";
    int fd=open(path,O_CREAT|O_RDWR|O_EXCL,0600);
    CHECK(fd>=0);
    int second=dup(fd);
    CHECK(second>=0);
    for (int i=0;i<N;i++) data[i]=(i+71*i/P)%251;
    CHECK(write(fd,data,N)==N && unlink(path)==0);
    for (int i=0;i<480;i++) {
        int pos=(i*761)%(N-4096);
        int left=i%3==1?17:0;
        v[0]=(struct iovec){dst+P-9,left};
        v[1]=(struct iovec){dst,1024-left};
        CHECK(lseek(fd,pos,SEEK_SET)==pos && readv(fd,v,2)==1024);
        CHECK(!memcmp(dst+P-9,data+pos,left) && !memcmp(dst,data+pos+left,1024-left));
    }
    CHECK(lseek(second,0,SEEK_SET)==0);
    for (int i=0;i<24;i++) {
        CHECK(read(fd,dst,1024)==1024 && !memcmp(data+i*1024,dst,1024));
    }
    CHECK(read(fd,dst,1024)==0 && lseek(second,0,SEEK_CUR)==N);
    unsigned char *z=mmap(NULL,2*P,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
    CHECK(z!=MAP_FAILED);
    z[0]=99; data[0]=99;
    for (int n=0;n<16;n++) {
        v[0]=(struct iovec){z+7,1000};
        v[1]=(struct iovec){dst,0};
        CHECK(!lseek(fd,0,SEEK_SET) && readv(fd,v,2)==1000);
        memmove(data+7,data,1000);
        for(int i=0;i<P;i++) if(z[i]!=data[i]) {printf("BADV n=%d i=%d z=%u expected=%u\n",n,i,z[i],data[i]);break;}
        CHECK(!memcmp(z,data,P));
    }
    CHECK(!munmap(z,2*P));
    CHECK(!ftruncate(second,11) && !lseek(fd,0,SEEK_SET));
    v[0]=(struct iovec){dst,1024};
    memset(dst,0xcc,P);
    CHECK(readv(fd,v,2)==11 && !memcmp(dst,data,11) && dst[11]==0xcc);
    CHECK(!close(fd) && !close(second));
    puts("TMP VECTORS PASS 480 mutable arrays, shared offset, overlap, unlink and truncate");
}
