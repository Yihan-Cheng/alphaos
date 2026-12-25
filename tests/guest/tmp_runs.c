#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <fcntl.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include <sys/syscall.h>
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
    // A second write can stay within a private run across a page
    // boundary. Grow through a hole and verify it again after promotion.
    {
        int fd=open(name,O_RDWR|O_CREAT|O_EXCL,0600);
        CHECK(fd>=0 && write(fd,src,2*P+1)==2*P+1);
        CHECK(pwrite(fd,"xyz",3,2*P-2)==3);
        CHECK(pwrite(fd,"!",1,3*P-1)==1);
        CHECK(pread(fd,dst,S,0)==3*P && !memcmp(dst,src,2*P-2));
        CHECK(!memcmp(dst+2*P-2,"xyz",3) && dst[3*P-1]=='!');
        for (int j=2*P+1;j<3*P-1;j++) CHECK(dst[j]==0);
        unsigned char *p=mmap(NULL,3*P,PROT_READ,MAP_SHARED,fd,0);
        CHECK(p!=MAP_FAILED && !memcmp(p,dst,3*P));
        CHECK(!munmap(p,3*P) && !close(fd) && !unlink(name));
    }
    {
        int fd=open(name,O_RDWR|O_CREAT|O_EXCL,0600);
        CHECK(fd>=0 && write(fd,src,S)==S);
        // Punch a promoted middle page. The old slot must not survive
        // when the hole is refilled and the file is mapped again.
        CHECK(syscall(SYS_fallocate,fd,3,P,P)==0);
        CHECK(pread(fd,dst,P,P)==P);
        for (int j=0;j<P;j++) CHECK(!dst[j]);
        CHECK(pwrite(fd,"!",1,P+32)==1);
        unsigned char *p=mmap(NULL,S,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
        CHECK(p!=MAP_FAILED && p[P+32]=='!' && p[P+31]==0 && p[P+33]==0);
        p[P]=67;
        CHECK(pread(fd,dst,1,P)==1 && dst[0]==67);
        CHECK(!munmap(p,S) && !close(fd) && !unlink(name));
    }
    // Exceed the short-run cache and interleave single-page churn. Keep
    // every short extent live until its contents have been independently read.
    for (int round=0;round<2;++round) {
        for(int i=0;i<1120;++i) {
            char path[64];
            snprintf(path,sizeof path,"/var/tmp/run-%d",i);
            int n=2*P+1+(i%P);
            int fd=open(path,O_WRONLY|O_CREAT|O_EXCL,0600);
            memcpy(src,&i,sizeof i);
            src[n-1]=(unsigned char)(i+round);
            CHECK(fd>=0 && write(fd,src,n)==n && !close(fd));
        }
        for(int j=0;j<1120;++j) {
            int i=j*31%1120, marker=-1;
            char path[64];
            snprintf(path,sizeof path,"/var/tmp/run-%d",i);
            int fd=open(path,O_RDONLY),n=2*P+1+(i%P);
            unsigned char tag;
            CHECK(fd>=0 && pread(fd,&marker,sizeof marker,0)==sizeof marker && marker==i);
            CHECK(pread(fd,&tag,1,n-1)==1 && tag==(unsigned char)(i+round));
            CHECK(!close(fd) && !unlink(path));
            fd=open(name,O_RDWR|O_CREAT|O_EXCL,0600);
            CHECK(fd>=0 && write(fd,src,P)==P && !close(fd) && !unlink(name));
        }
    }
    puts("EXTENT PASS 2240 multi-page lifetimes, interleaved singles, random release and reuse");
    puts("RUN PASS dense writes, st_blocks, mmap, partial tails, sparse growth and truncation");
    return 0;
}
