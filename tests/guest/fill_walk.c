#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
enum { N=128*4096 };
__attribute__((noinline))
static void set4(uint64_t *p,uint64_t *end,uint64_t v) {
    volatile uint64_t *q=p;
    while(q!=end){q[0]=v; q[1]=v; q[2]=v; q[3]=v; q+=4;}
}
int main(void){
    uint64_t *p=mmap(NULL,N+4096,3,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    if(p==MAP_FAILED||mprotect((char*)p+N,4096,PROT_NONE)) return 1;
    size_t n=N/8;
    uint64_t tag=0x1080102701234567ULL;
    for(unsigned j=0;j<n;j++) p[j]=tag;
    for(unsigned i=0;i<173;i++){
        size_t start=(i&31), end=n-((32-start)&31);
        uint64_t a=start?p[start-1]:0,b=end<n?p[end]:0;
        uint64_t v=tag^(i*0xc1a30973455801feULL);
        set4(p+start,p+end,v);
        if ((start&&p[start-1]!=a)||(end<n&&p[end]!=b))return 2;
        if(i%12==0) for(size_t j=start;j<end;j++) if(p[j]!=v)return 3;
        for(unsigned j=512;j<n-512;j+=512) if (p[j]!=v) return 4;
    }
    set4(p,p+n,tag);
    pid_t pid=fork();
    if(pid<0) return 5;
    if(!pid){
        for(unsigned j=0;j<n;j+=512) p[j]=j;
        for(unsigned j=0;j<n;j++) if(p[j]!=(j%512?tag:j))_exit(6);
        _exit(0);
    }
    int st;
    if(waitpid(pid,&st,0)!=pid || st) return 7;
    for(unsigned j=0;j<n;j++) if(p[j]!=tag)return 8;
    for(unsigned j=0;j<n;j+=512) p[j]=j;
    for(unsigned j=0;j<n;j++)if(p[j]!=(j%512?tag:j))return 9;
    if(mprotect(p+512*91,4096,PROT_READ))return 10;
    pid=fork();
    if(pid<0)return 11;
    if(!pid){set4(p,p+n,0x000142010041121ULL);_exit(12);}
    if(waitpid(pid,&st,0)!=pid || !WIFSIGNALED(st)||WTERMSIG(st)!=SIGSEGV)return 13;
    if(mprotect(p+512*91,4096,3)) return 14;
    for(unsigned i=0;i<100;i++) memset((char*)p+i, (unsigned char)i,N-i);
    for(unsigned j=0;j<N;j++)if(((unsigned char*)p)[j]!=(j<99?j:99))return 15;
    puts("FILL WALK PASS prefix, tail, COW, fork, guard, protection, refill");return 0;
}
