#define _GNU_SOURCE
#include <unistd.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <errno.h>
#include <string.h>

#define CHECK(c) do { if(!(c)) { dprintf(1,"SCRUB FAIL line=%d errno=%d\n",__LINE__,errno); _exit(1); } } while(0)
enum { P=4096, N=10243, SIZE=P*N };
static long available(void) {
    FILE *f=fopen("/proc/meminfo","r");
    long n=0;
    CHECK(f && fscanf(f,"MemTotal: %*ld kB\nMemFree: %ld",&n)==1);
    fclose(f);
    return n;
}
int main(void) {
    alarm(35);
    long before=available();
    for(int r=0;r<3;r++) {
        unsigned char *p=mmap(NULL,SIZE,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
        CHECK(p!=MAP_FAILED);
        for(int n=0;n<N;n++) {
            unsigned char *page=p+P*n;
            page[0]=(unsigned char)(n%251+1);
            uint64_t acc=0;
            for(int j=1;j<8;j++)acc|=page[j];
            for(int j=1;j<P/8;j++)acc|=((uint64_t*)page)[j];
            CHECK(!acc);
            page[P-1]=0xa4;
        }
        CHECK(before-available()>=SIZE/1024-256);
        int child=fork(),st=0;
        CHECK(child>=0);
        if(!child) {
            for(int i=0;i<N;i+=17) memset(p+i*P,0x45,P);
            _exit(0);
        }
        CHECK(waitpid(child,&st,0)==child && st==0);
        for(int i=0;i<N;i++) CHECK(p[i*P]==i%251+1 && p[i*P+P-1]==0xa4);
        memset(p,0x6d,SIZE);
        CHECK(!munmap(p,SIZE));
        usleep(50000);
        long now=available();
        CHECK(now>=before-1024 && now<=before+1024);
        printf("SCRUB cycle %d MemFree %ld -> %ld KiB\n",r+1,before,now);
    }
    puts("SCRUB PASS 3 x 10243 pages, full zero check, dirty reuse, COW and accounting");
}
