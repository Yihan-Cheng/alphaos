#define _GNU_SOURCE
#include <sys/syscall.h>
#include <unistd.h>
#include <signal.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#define CHECK(x) do { if (!(x)) {printf("MASK FAIL line=%d errno=%d\n",__LINE__,errno);return 1;} } while(0)
static long mask(void *in,void *out) {
    return syscall(SYS_rt_sigprocmask,SIG_SETMASK,in,out,8);
}
int main(void){
    unsigned long restore=0,a=1UL<<(SIGUSR1-1),b=1UL<<(SIGUSR2-1),got;
    unsigned char *base=mmap(0,8192,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(base!=MAP_FAILED);
    unsigned char *p=base+4093;
    CHECK(mask(&a,&restore)==0);
    memcpy(p,&b,8);
    CHECK(mask(p,p-1)==0);
    memcpy(&got,p-1,8);
    CHECK(got==a && mask(NULL,&got)==0 && got==b);
    CHECK(!mprotect(base+4096,4096,PROT_NONE));
    memset(p,0x33,3);
    CHECK(mask(&a,p)==-1 && errno==EFAULT && p[0]==0x33 && p[2]==0x33);
    CHECK(mask(p,NULL)==-1 && errno==EFAULT);
    CHECK(mask(&restore,&got)==0 && got==b);
    CHECK(!munmap(base,8192));
    puts("MASK PASS overlap, unaligned page crossing, fault atomicity");
    return 0;
}
