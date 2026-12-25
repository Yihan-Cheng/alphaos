#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <fcntl.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) {printf("RUN FAIL line %d errno %d\n",__LINE__,errno);return 1;} } while (0)
enum { P=4096, S=4*P };
static unsigned char src[S], dst[S+1];
int main(void) {
    const char *name="/var/tmp/run-promote";
    for (int i=0; i<S; i++) src[i]=(i+37*i/P)%251;
    int lengths[]={P+1,2*P,2*P+3,3*P-1,3*P,3*P+1,S};
    for (int i=0;i<7;i++) {
        int n=lengths[i], pages=(n+P-1)/P;
        int fd=open(name,O_RDWR|O_CREAT|O_EXCL,0600);
        CHECK(fd>=0 && write(fd,src,n)==n);
        struct stat st;
        CHECK(fstat(fd,&st)==0 && st.st_size==n && st.st_blocks==pages*8);
        memset(dst,0xff,sizeof dst);
        CHECK(pread(fd,dst,n+1,0)==n && !memcmp(dst,src,n) && dst[n]==0xff);
        unsigned char *p=mmap(NULL,pages*P,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
        CHECK(p!=MAP_FAILED && !memcmp(p,src,n));
        for (int j=n;j<pages*P;j++) CHECK(p[j]==0);
        p[P]^=0x4f;
        CHECK(pread(fd,dst,1,P)==1 && dst[0]==(unsigned char)(src[P]^0x4f));
        CHECK(!munmap(p,pages*P) && !unlink(name) && !close(fd));
        fd=open(name,O_RDWR|O_CREAT|O_EXCL,0600);
        CHECK(fd>=0 && write(fd,src,n)==n && pwrite(fd,"y",1,0)==1);
        CHECK(pwrite(fd,"x",1,S)==1 && pread(fd,dst,S+1,0)==S+1);
        CHECK(dst[0]=='y' && !memcmp(dst+1,src+1,n-1) && dst[S]=='x');
        for (int j=n;j<S;j++) CHECK(dst[j]==0);
        CHECK(!ftruncate(fd,73) && !ftruncate(fd,S) && pread(fd,dst,S,0)==S);
        for (int j=73;j<S;j++) CHECK(dst[j]==0);
        CHECK(!close(fd) && !unlink(name));
    }
    puts("RUN PASS dense writes, st_blocks, mmap, partial tails, sparse growth and truncation");
    return 0;
}
