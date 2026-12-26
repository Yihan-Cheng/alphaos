#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/syscall.h>
#include <sys/mman.h>
#include <errno.h>
#define CHECK(x) do { if (!(x)) {printf("WINDOW FAIL at %d errno=%d\n",__LINE__,errno);return 1;} } while (0)
static unsigned char src[8192] __attribute__((aligned(4096)));
static unsigned char dest[8192] __attribute__((aligned(4096)));
static inline void seed(unsigned long n){
#ifdef __loongarch__
    __asm__ volatile("movgr2fr.d $f0,%0"::"r"(n):"$f0","memory");
#else
    __asm__ volatile("fmv.d.x ft0,%0"::"r"(n):"ft0","memory");
#endif
}
static inline unsigned long fetch(void) {
    unsigned long x;
#ifdef __loongarch__
    __asm__ volatile("movfr2gr.d %0,$f0":"=r"(x)::"memory");
#else
    __asm__ volatile("fmv.x.d %0,ft0":"=r"(x)::"memory");
#endif
    return x;
}
static inline long reader(int fd,unsigned char *p,long n) {
#ifdef __loongarch__
    register long val __asm__("$a0")=fd, arg __asm__("$a1")=(long)p;
    register long len __asm__("$a2")=n, nr __asm__("$a7")=SYS_read;
    __asm__ volatile("syscall 0":"+r"(val):"r"(arg),"r"(len),"r"(nr):"memory");
#else
    register long val __asm__("a0")=fd, arg __asm__("a1")=(long)p;
    register long len __asm__("a2")=n, nr __asm__("a7")=SYS_read;
    __asm__ volatile("ecall":"+r"(val):"r"(arg),"r"(len),"r"(nr):"memory");
#endif
    return val;
}
int main(void) {
    const char *path="/musl/page_window.bin";
    int fd=open(path,O_CREAT|O_EXCL|O_RDWR,0600);
    for (int i=0;i<8192;i++)src[i]=(i*11+(i>>8)*37)&255;
    CHECK(fd>=0 && write(fd,src,8111)==8111);
    int dupfd=dup(fd);
    CHECK(dupfd>=0);
    int sizes[]={256,512,768,1024,2048,4096,512,256};
    for(int j=0;j<8;j++){
        long n=sizes[j];
        unsigned char *dst=dest+(j==6?1:j==7?3968:0);
        CHECK(lseek(dupfd,0,SEEK_SET)==0);
        long pos=0;
        while(pos<8111){
            memset(dst,0xaa,n+1);
            seed(0x387b9UL+pos);
            long r=reader(fd,dst,n);
            CHECK(fetch()==0x387b9UL+pos);
            CHECK(r==(8111-pos<n?8111-pos:n));
            CHECK(!memcmp(dst,src+pos,r)&&dst[r]==0xaa);
            pos+=r;
        }
        CHECK(reader(fd,dst,n)==0 && lseek(dupfd,0,SEEK_CUR)==pos);
    }
    CHECK(!close(dupfd) && !close(fd) && !unlink(path));
    puts("WINDOW PASS live offset, data, FP0, cross-page, alignment and EOF");
    return 0;
}
