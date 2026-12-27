#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { dprintf(1,"IO BOUNDS FAIL %d errno %d\n",__LINE__,errno); _exit(1); } } while (0)
#define P 4096
#define BASE "/var/tmp/name-window"
#define LONG BASE "/long-directory-with-more-than-fifty-six-bytes"
#define SHORT BASE "/a"
static char names[5][128] __attribute__((aligned(128))) = {
    LONG "/1", SHORT "/1", SHORT "/2", SHORT "/3", LONG "/3"
};
static unsigned char src[P] __attribute__((aligned(P)));
static unsigned char dst[2*P] __attribute__((aligned(P)));

static void siblings(void) {
    CHECK(!mkdir(BASE,0700) && !mkdir(LONG,0700) && !mkdir(SHORT,0700));
    for (int i=4; i>=0; --i) {
        int fd=open(names[i],O_CREAT|O_EXCL|O_RDWR,0600);
        unsigned char c=i+1;
        CHECK(fd>=0 && write(fd,&c,1)==1 && !close(fd));
    }
    char empty[64] __attribute__((aligned(64))) = SHORT "/3";
    memset(empty,0,(sizeof(BASE)/8)*8);
    CHECK(!unlink(names[0]) && !unlink(names[1]) && !unlink(names[2]));
    // Nothing after the first NUL is part of this name.
    CHECK(unlink(empty)==-1);
    for (int i=3; i<=4; ++i) {
        int fd=open(names[i],O_RDONLY);
        unsigned char c=0;
        CHECK(fd>=0 && read(fd,&c,1)==1 && c==i+1 && !close(fd) && !unlink(names[i]));
    }
    CHECK(!rmdir(SHORT) && !rmdir(LONG) && !rmdir(BASE));
    puts("SIBLING PASS long and short parents, empty name, same leaf");
}

static void io_lengths(void) {
    int fd=open("copy-bounds.bin",O_RDWR|O_CREAT|O_EXCL,0600);
    CHECK(fd>=0);
    for (unsigned i=0; i<P; i++) src[i]=(i*113u+17u)^(i>>7);
    CHECK(write(fd,src,P)==P);
    for (unsigned n=8; n<=P; n+=8) {
        src[n-1]^=0x7f;
        for(int i=0;i<4;i++) CHECK(pwrite(fd,src,n,0)==(ssize_t)n);
        memset(dst+P-1,0xa5,P+1);
        for(int i=0;i<4;i++) CHECK(pread(fd,dst+P,n,0)==(ssize_t)n);
        CHECK(dst[P-1]==0xa5 && !memcmp(src,dst+P,n));
        for(unsigned i=n;i<P;i++) CHECK(dst[P+i]==0xa5);
    }
    CHECK(pread(fd,dst,P,0)==P && !memcmp(src,dst,P));
    CHECK(!close(fd) && !unlink("copy-bounds.bin"));
    puts("COPY PASS 512 sizes from 8 to 4096, repeated positional IO and guards");
}

static void same_page(void) {
    int p[2], st;
    CHECK(!pipe(p) && p[1]<64);
    uint64_t *set=mmap(NULL,P,PROT_READ|PROT_WRITE,MAP_ANONYMOUS|MAP_PRIVATE,-1,0);
    CHECK(set!=MAP_FAILED);
    uint64_t zero[2]={0}, rd=1ULL<<p[0], wr=1ULL<<p[1];
    set[0]=rd;
    set[511]=wr;
    pid_t child=fork();
    CHECK(child>=0);
    if (!child) {
        CHECK(syscall(SYS_pselect6,p[1]+1,set,set+511,0,zero,0)==1);
        CHECK(!set[0] && set[511]==wr);
        _exit(0);
    }
    CHECK(waitpid(child,&st,0)==child && !st && set[0]==rd && set[511]==wr);
    CHECK(!mprotect(set,P,PROT_READ));
    errno=0;
    CHECK(syscall(SYS_pselect6,p[1]+1,set,set+511,0,zero,0)==-1 && errno==EFAULT);
    CHECK(set[0]==rd && set[511]==wr);
    CHECK(!munmap(set,P) && !close(p[0]) && !close(p[1]));
    puts("SELECT PAGE PASS COW and read-only result buffers");
}
int main(void) {
    alarm(20);
    siblings();
    io_lengths();
    same_page();
    puts("IO BOUNDS PASS");
    return 0;
}
