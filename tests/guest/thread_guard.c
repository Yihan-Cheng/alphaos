#define _GNU_SOURCE
#include <stdio.h>
#include <unistd.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <sys/syscall.h>
#include <sys/mman.h>
#include <errno.h>
#include <stdlib.h>
#define CHECK(x) do {if(!(x)){printf("THREAD FAIL %d errno=%d\n",__LINE__,errno);exit(1);}} while(0)
enum {N=96, P=4096};
static pthread_t t[N];
static atomic_int entered,leave;
static int tids[N];
static _Thread_local int local;
static void *worker(void *v){
    intptr_t i=(intptr_t)v;
    local=1200+i;
    tids[i]=syscall(SYS_gettid);
    atomic_fetch_add(&entered,1);
    while(!atomic_load(&leave)) sched_yield();
    return (void*)(intptr_t)local;
}
int main(void) {
    alarm(60);
    int pipefd[2]; CHECK(!pipe(pipefd));
    for(int i=0;i<3;i++){
        unsigned char *p=mmap(NULL,8*P,PROT_NONE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
        CHECK(p!=MAP_FAILED);
        int start=i==0, end=i==1?7:8;
        CHECK(!mprotect(p+start*P,(end-start)*P,PROT_READ|PROT_WRITE));
        if(i<2){
            int guard=i==0?0:7;
            CHECK(write(pipefd[1],p+guard*P,1)==-1 && errno==EFAULT);
        }
        for(int n=start;n<end;n++){CHECK(!p[n*P]); p[n*P]=n+9;}
        CHECK(!mprotect(p,P*8,PROT_READ|PROT_WRITE));
        for(int n=0;n<8;n++) CHECK(p[n*P]==((n>=start && n<end)?n+9:0));
        CHECK(!munmap(p,P*8));
    }
    CHECK(!close(pipefd[0]) && !close(pipefd[1]));
    for(int j=0;j<3;j++){
        atomic_store(&entered,0);atomic_store(&leave,0);
        for(int i=0;i<N;i++) CHECK(pthread_create(&t[i],NULL,worker,(void*)(intptr_t)i)==0);
        while(atomic_load(&entered)!=N) sched_yield();
        for(int i=0;i<N;i++) {
            CHECK(tids[i]>0 && tids[i]!=getpid());
            for(int k=0;k<i;k++) CHECK(tids[i]!=tids[k]);
        }
        atomic_store(&leave,1);
        for(int i=N-1;i>=0;i--){
            void *val;
            CHECK(!pthread_join(t[i],&val) && (intptr_t)val==1200+i);
        }
    }
    puts("THREAD PASS 3x96 live TIDs, TLS, reverse joins, both stack guards and reprotection");
}
