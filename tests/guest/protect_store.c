#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>
#define CHECK(c) do { if (!(c)) {dprintf(1,"PROTECT FAIL line=%d errno=%d\n",__LINE__,errno);_exit(1);} }while(0)
static void fault(int s) { _exit(s==SIGSEGV ? 66 : 67); }
static volatile unsigned char *fresh(void) {
    void *p=mmap(0,4096,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(p!=MAP_FAILED);
    return p;
}
int main(void){
    int failed=0;
    for(int touch=0;touch<2;touch++) for(int prot=0;prot<2;prot++){
        pid_t pid=fork();
        CHECK(pid>=0);
        if(!pid){
            *fresh()=1;
            volatile unsigned char *p=fresh();
            if(touch) *p=61;
            CHECK(mprotect((void *)p,4096,prot?PROT_READ:PROT_NONE)==0);
            if(prot) CHECK(*p==(touch?61:0));
            CHECK(signal(SIGSEGV,fault)!=SIG_ERR);
            *p=98;
            _exit(42);
        }
        int status;
        CHECK(waitpid(pid,&status,0)==pid);
        printf("PROTECT touch=%d prot=%d result=%d (66=fault,42=store)\n",touch,prot,WEXITSTATUS(status));
        if(!WIFEXITED(status)||WEXITSTATUS(status)!=66) failed++;
    }
    CHECK(failed==0);
    puts("PROTECT PASS four direct stores refused after downgrade");
    return 0;
}
