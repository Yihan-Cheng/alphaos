// Long tmpfs reads must act like a copy across later writes and mapping changes.
#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/wait.h>
#include <stdio.h>
#include <unistd.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>

#define CHECK(c) do { if (!(c)) { printf("ZREAD FAIL line %d %s errno %d\n", __LINE__, #c, errno); exit(1); } } while (0)
enum { P=4096, N=16*P, L=8*N, RW=PROT_READ|PROT_WRITE };
static unsigned char zeros[N];
static void rewind_read(int fd, unsigned char *data) {
    CHECK(lseek(fd,0,SEEK_SET)==0);
    CHECK(read(fd,data,N)==N);
    CHECK(lseek(fd,0,SEEK_CUR)==N);
}

int main(void) {
    int fd=open("/var/tmp/zero.read",O_RDWR|O_CREAT|O_TRUNC,0600);
    CHECK(fd>=0);
    unsigned char *p=mmap(NULL,N+2*P,RW,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(p!=MAP_FAILED);
    memset(p,0xad,N+2*P);
    p+=P;
    for (int j=0;j<L/N;j++) CHECK(write(fd,zeros,N)==N);
    CHECK(lseek(fd,0,SEEK_SET)==0);
    for (int i=0;i<L/N;i++) {
        CHECK(read(fd,p,N)==N && !memcmp(p,zeros,N));
        p[i*P]=i+1;
        CHECK(p[-1]==0xad && p[N]==0xad);
    }
    rewind_read(fd,p);
    CHECK(!memcmp(p,zeros,N));
    // Repeated reads spanning a page-table boundary, then change one
    // page in the second leaf and check the original file bytes win.
    size_t leaf=512*P, area_size=2*leaf+N;
    unsigned char *area=mmap(NULL,area_size,RW,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(area!=MAP_FAILED);
    size_t advance=leaf-((size_t)area % leaf);
    unsigned char *cross=area+advance+leaf-N/2;
    memset(cross-1,0x6a,N+2);
    for (int i=0; i<3; ++i) {
        rewind_read(fd,cross);
        CHECK(!memcmp(cross,zeros,N) && cross[-1]==0x6a && cross[N]==0x6a);
        if (i==1) cross[N-3]=0x44;
    }
    CHECK(!munmap(area,area_size));
    pid_t pid=fork(); CHECK(pid>=0);
    if (!pid) { p[0]=0x41; p[N-1]=0x77; _exit(p[0]!=0x41 || p[N-1]!=0x77); }
    int status; CHECK(waitpid(pid,&status,0)==pid && status==0 && !memcmp(p,zeros,N));
    CHECK(pwrite(fd,"Q",1,N-1)==1 && !memcmp(p,zeros,N));
    rewind_read(fd,p); CHECK(p[N-1]=='Q');
    CHECK(pwrite(fd,zeros,1,N-1)==1);
    rewind_read(fd,p); CHECK(!memcmp(p,zeros,N));
    unsigned char *m=mmap(NULL,L,RW,MAP_SHARED,fd,0);
    CHECK(m!=MAP_FAILED);
    m[P*3+17]=0x79; CHECK(!memcmp(p,zeros,N));
    rewind_read(fd,p); CHECK(p[P*3+17]==0x79);
    m[P*3+17]=0; m[N-1]=33;
    CHECK(p[P*3+17]==0x79 && !p[N-1]);
    CHECK(!munmap(m,L));
    rewind_read(fd,p); CHECK(p[N-1]==33 && p[P*3+17]==0);
    for (int j=0;j<L/P;j++) {
        unsigned char v=(unsigned char)(j+3);
        CHECK(pwrite(fd,&v,1,j*P+11)==1);
    }
    m=mmap(NULL,L,PROT_READ,MAP_SHARED,fd,0); CHECK(m!=MAP_FAILED);
    for (int j=0;j<L/P;j++) CHECK(m[j*P+11]==(unsigned char)(j+3));
    CHECK(!munmap(m,L));
    CHECK(!ftruncate(fd,0));
    CHECK(write(fd,zeros,N)==N);
    CHECK(lseek(fd,0,SEEK_SET)==0 && write(fd,zeros,N)==N);
    CHECK(lseek(fd,0,SEEK_SET)==0 && !mprotect(p+7*P,P,PROT_NONE));
    CHECK(read(fd,p,N)==-1 && errno==EFAULT && lseek(fd,0,SEEK_CUR)==0);
    CHECK(!mprotect(p+7*P,P,RW));
    rewind_read(fd,p); CHECK(!memcmp(p,zeros,N));
    CHECK(!ftruncate(fd,N-19)); p[N-19]=0x9b;
    CHECK(lseek(fd,0,SEEK_SET)==0 && read(fd,p,N)==N-19 && p[N-19]==0x9b);
    CHECK(!munmap(p-P,N+2*P) && !close(fd) && !unlink("/var/tmp/zero.read"));
    puts("ZREAD PASS 128 pages, aliases, fork, overwrite, invalid middle, truncate and EOF");
    return 0;
}
