#define _GNU_SOURCE
#include <signal.h>
#include <stdlib.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) {printf("SIGNAL FAIL at %d\n",__LINE__); exit(1);} } while(0)
static volatile sig_atomic_t observed;
static void handler(int sig) { observed=sig; }
int main(void) {
    struct sigaction sa={.sa_handler=handler},old;
    sigemptyset(&sa.sa_mask);
    CHECK(!sigaction(SIGUSR1,&sa,NULL));
    int pid=fork(),status;
    CHECK(pid>=0);
    if(!pid) {
        for(int i=0;i<64;i++) {
            CHECK(!sigaction(SIGUSR1,&sa,&old));
            CHECK(old.sa_handler==handler && !sigismember(&old.sa_mask,SIGUSR2));
        }
        sigaddset(&sa.sa_mask,SIGUSR2);
        CHECK(!sigaction(SIGUSR1,&sa,NULL));
        CHECK(!sigaction(SIGUSR1,NULL,&old) && sigismember(&old.sa_mask,SIGUSR2));
        CHECK(!raise(SIGUSR1) && observed==SIGUSR1);
        CHECK(signal(SIGUSR1,SIG_IGN)==handler);
        observed=0;
        CHECK(!raise(SIGUSR1) && !observed);
        _exit(0);
    }
    CHECK(waitpid(pid,&status,0)==pid && status==0);
    CHECK(!sigaction(SIGUSR1,NULL,&old) && old.sa_handler==handler);
    CHECK(!sigismember(&old.sa_mask,SIGUSR2) && !raise(SIGUSR1) && observed==SIGUSR1);
    puts("SIGNAL PASS repeated install, changed mask, delivery, ignore and fork isolation");
    return 0;
}
