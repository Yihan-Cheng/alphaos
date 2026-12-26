#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>
#define CHECK(c) do{if(!(c)){dprintf(1,"SIG ABI FAIL line=%d errno=%d\n",__LINE__,errno);_exit(1);}}while(0)
static void h1(int s) {}
static void h2(int s) {}
static long act(void *in, void *out) {
    return syscall(SYS_rt_sigaction, SIGUSR1, in, out, 8);
}
int main(void){
    unsigned char *p=mmap(NULL,8192,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(p!=MAP_FAILED && !mprotect(p+4096,4096,PROT_NONE));
    unsigned long a[4]={(uintptr_t)h1,0,1UL<<(SIGUSR2-1),0};
    unsigned long b[4]={(uintptr_t)h2,0,0,0};
    unsigned char *end=p+4096-24;
    memcpy(end,a,24);
    CHECK(!act(end,NULL));
    memcpy(p+3,b,24);
    CHECK(!act(p+3,p+3) && !memcmp(p+3,a,24));
    CHECK(act(a,end+1)<0 && errno==EFAULT);
    CHECK(!act(NULL,p+5) && !memcmp(p+5,b,24));
    a[1]=0x04000000UL; a[2]=0x258; a[3]=4;
    memcpy(end,a,24);
    CHECK(act(end,NULL)<0 && errno==EFAULT);
    CHECK(!act(a,NULL));
    CHECK(act(NULL,end)<0 && errno==EFAULT);
    CHECK(!act(NULL,p+1) && !memcmp(p+1,a,32));
    // An aligned exchange straddles two resident stack pages.
    // Mutate a word on the second page after repeated installations.
    unsigned char stack[4*4096] __attribute__((aligned(4096)));
    unsigned char *new=stack+4096-16, *old=stack+3*4096-8;
    memcpy(new,a,32);
    for(int i=0;i<50;i++) {
        memset(old,0x55,32);
        CHECK(!act(new,old) && !memcmp(old,a,32));
    }
    a[3]=8;
    memcpy(new,a,32);
    CHECK(!act(new,old) && !memcmp(old,a,24) && old[24]==4);
    CHECK(!act(NULL,old) && !memcmp(old,a,32));
    puts("SIG ABI PASS 24/32 byte frames, unaligned alias, guard page and failed exchange");
    return 0;
}
