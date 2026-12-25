#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/wait.h>
#include <sys/syscall.h>
#include <unistd.h>
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <poll.h>
#include <stdlib.h>
#define CHECK(expr) do { if (!(expr)) {printf("PIPE VM FAIL %d errno %d\n",__LINE__,errno);exit(1);} } while (0)
enum { N=32768 };
static unsigned char *area(int flags) {
    unsigned char *p=mmap(NULL,2*N,PROT_READ|PROT_WRITE,MAP_ANONYMOUS|flags,-1,0);
    CHECK(p!=MAP_FAILED);
    memset(p,0x66,2*N);
    return p;
}
static void same(unsigned char *p,int c,size_t n) {
    for (size_t i=0;i<n;i++) CHECK(p[i]==c);
}
int main(void) {
    alarm(30);
    int f[2],status;
    unsigned char *p=area(MAP_PRIVATE), *q=area(MAP_PRIVATE), *shared=area(MAP_SHARED);
    CHECK(!pipe(f));
    CHECK(write(f[1],p,N)==N && write(f[1],p,N)==N);
    struct pollfd pollset[]={{f[0],POLLIN,0},{f[1],POLLOUT,0}};
    CHECK(poll(pollset,2,0)==1 && (pollset[0].revents&POLLIN));
    memset(p,'C',N);
    CHECK(read(f[0],q,N)==N);
    same(q,0x66,N);
    memset(q,'B',N);
    same(p,'C',N);
    CHECK(write(f[1],"tail",4)==4);
    CHECK(read(f[0],q,19)==19 && read(f[0],q+19,N-19)==N-19);
    same(q,0x66,N);
    CHECK(read(f[0],q,4)==4 && !memcmp(q,"tail",4));
    CHECK(write(f[1],shared,N)==N);
    memset(shared,'A',N);
    CHECK(read(f[0],q+128,N)==N);
    same(q+128,0x66,N);
    int pid=fork();
    CHECK(pid>=0);
    if (!pid) {
        CHECK(!close(f[0]));
        for (int i=0;i<60;i++) {
            memset(p,i,N);
            CHECK(write(f[1],p,N)==N);
            memset(p,255,N);
        }
        _exit(0);
    }
    CHECK(!close(f[1]));
    for (int i=0;i<60;i++) {
        int off=i%2 ? 128 : 0;
        CHECK(read(f[0],q+off,N)==N);
        same(q+off,i,N);
        memset(q+off,200,N);
    }
    CHECK(read(f[0],q,N)==0 && !close(f[0]));
    CHECK(waitpid(pid,&status,0)==pid && status==0);
    puts("PIPE PASS full queue, COW snapshot, partial reads, byte tail, shared source, fork and EOF");
    // Exercise growing, shrinking and touching the heap without using
    // the libc allocator until the original break has been restored.
    unsigned long base=syscall(SYS_brk,0);
    unsigned long start=(base+4095)&~4095UL;
    for (int pass=0;pass<2;pass++) {
        for (unsigned i=0;i<64;i++) {
            unsigned long next=start+(i+1)*4096;
            CHECK(syscall(SYS_brk,next)==next);
            volatile unsigned char *page=(void *)(next-4096);
            CHECK(!page[0] && !page[4095]);
            page[0]=page[4095]=i+1;
        }
        CHECK(!pipe(f));
        memset((void *)start, 0x52, N);
        CHECK(write(f[1], (void *)start, N)==N);
        memset((void *)start, 0x78, N);
        CHECK(read(f[0], (void *)(start+N), N)==N);
        same((void *)(start+N), 0x52, N);
        same((void *)start, 0x78, N);
        CHECK(!close(f[0]) && !close(f[1]));
        CHECK(syscall(SYS_brk,base)==base);
    }
    puts("HEAP PASS 128 growth steps, shrink and zero on reuse");
    const unsigned steps[]={1,1,5,9,13,17,32,33};
    for(int pass=0; pass<2; ++pass) {
        unsigned long end=start;
        for(size_t i=0;i<sizeof steps/sizeof steps[0];++i) {
            unsigned long next=end+steps[i]*4096UL;
            CHECK(syscall(SYS_brk,next)==next);
            volatile unsigned char *tail=(void *)(next-16);
            CHECK(!tail[0] && !tail[15]);
            tail[0]=0x52; tail[15]=0x78;
            end=next;
        }
        unsigned long cursor=start;
        for(size_t i=0;i<sizeof steps/sizeof steps[0];++i) {
            for(unsigned j=0;j<steps[i];++j,cursor+=4096) {
                volatile unsigned char *page=(void *)cursor;
                CHECK(!page[0] && !page[4079]);
                CHECK(page[4080]==(j+1==steps[i]?0x52:0));
                CHECK(page[4095]==(j+1==steps[i]?0x78:0));
                page[0]=0xaf;
            }
        }
        CHECK(syscall(SYS_brk,base)==base);
    }
    puts("HEAP TAIL PASS 1-33 page steps, zero holes, shrink and regrow");
    return 0;
}
