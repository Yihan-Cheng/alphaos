#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { dprintf(1,"SHARED-TID FAIL line %d errno %d\n",__LINE__,errno); _exit(1); } } while(0)
extern int __clone(int (*)(void *),void *,int,void *,int *,void *,int *);
static unsigned char stack[65536] __attribute__((aligned(16)));
static _Atomic int observed, clear_tid;
static int child(void *arg){
    int self = syscall(SYS_gettid);
    observed = self > 0 && self == atomic_load((_Atomic int *)arg)
        && self == clear_tid ? self : -1;
    return 0;
}
static int launch(int *ptid, int *ctid){
    const int flags=CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD
        |CLONE_PARENT_SETTID|CLONE_CHILD_SETTID|CLONE_CHILD_CLEARTID;
    return __clone(child,stack+sizeof(stack),flags,ptid,ptid,NULL,ctid);
}
static void reject(int *ptid,int *ctid){
    errno=0;
    int ret=launch(ptid,ctid);
    CHECK(ret==-EFAULT || (ret==-1 && errno==EFAULT));
}
static void valid(_Atomic int *ptid){
    observed=0;
    clear_tid=-2;
    int tid=launch((int *)ptid,(int *)&clear_tid);
    CHECK(tid>0 && *ptid==tid);
    for (;;) {
        int v=clear_tid;
        if (!v) break;
        CHECK(v==tid);
        long rc=syscall(SYS_futex,&clear_tid,0,v,NULL,NULL,0);
        CHECK(!rc || (rc<0 && (errno==EINTR || errno==EAGAIN)));
    }
    CHECK(observed==tid && *ptid==tid);
}
int main(void){
    alarm(20);
    unsigned char *mapping=mmap(NULL,8192,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(mapping!=MAP_FAILED);
    _Atomic int *ptid=(_Atomic int *)(mapping+4092);
    CHECK(!mprotect(mapping+4096,4096,PROT_NONE));
    valid(ptid);
    *ptid=-31;
    for (int i=0;i<16;i++){
        reject((int *)ptid,(int *)(mapping+4096));
        reject((int *)(mapping+4093),(int *)&clear_tid);
        reject((int *)((uintptr_t)ptid | (UINT64_C(1)<<63)),(int *)&clear_tid);
        CHECK(*ptid==-31 && !clear_tid);
    }
    CHECK(!mprotect(mapping,4096,PROT_READ));
    reject((int *)ptid,(int *)&clear_tid);
    CHECK(*ptid==-31);
    CHECK(!mprotect(mapping,4096,PROT_READ|PROT_WRITE));
    int sync[2];
    CHECK(!pipe(sync));
    pid_t pid=fork();
    CHECK(pid>=0);
    if(!pid){
        char token;
        close(sync[1]);
        CHECK(read(sync[0],&token,1)==1 && token=='x' && *ptid==-31);
        _exit(0);
    }
    close(sync[0]);
    valid(ptid);
    CHECK(write(sync[1],"x",1)==1);
    close(sync[1]);
    int status;
    CHECK(waitpid(pid,&status,0)==pid && WIFEXITED(status) && WEXITSTATUS(status)==0);
    for(int i=0;i<64;i++)valid(ptid);
    CHECK(!munmap(mapping,8192));
    puts("SHARED-TID PASS page end, COW, failed copyouts, child clear and wake");
    return 0;
}
