#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/select.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) {printf("SLICE FAIL line %d errno %d\n",__LINE__,errno);exit(1);} } while (0)
static volatile sig_atomic_t tick;
static void handler(int sig) { tick++; }

int main(void) {
    alarm(10);
    long mypid=getpid(), ppid=getppid();
    CHECK(mypid!=ppid && mypid==syscall(SYS_gettid));
    struct sigaction act={.sa_handler=handler};
    CHECK(!sigaction(SIGALRM,&act,NULL));
    struct itimerval t={.it_value={.tv_usec=8000}};
    CHECK(!setitimer(ITIMER_REAL,&t,0));
    long count=0;
    while (!tick && count<2000000) {
        CHECK(syscall(SYS_getppid)==ppid);
        count++;
    }
    CHECK(tick==1 && count>0 && syscall(SYS_getpid)==mypid);
    CHECK(signal(SIGALRM,SIG_DFL)!=SIG_ERR);
    alarm(8);
    int ack[2], start[2], status;
    CHECK(!pipe(ack) && !pipe(start));
    pid_t parent=fork();
    CHECK(parent>=0);
    if (!parent) {
        pid_t old=getpid(), baby=fork();
        CHECK(baby>=0);
        if(!baby) {
            close(ack[0]); close(start[0]);
            CHECK(getppid()==old && write(start[1],"S",1)==1);
            pid_t seen=old;
            // No voluntary scheduling point. A timer must return to the
            // full trap path and allow the parent to exit and reparent us.
            for(int i=0;i<3000000 && seen==old;i++) seen=syscall(SYS_getppid);
            CHECK(seen==1 && seen!=old && write(ack[1],"R",1)==1);
            _exit(0);
        }
        char token=0;
        CHECK(read(start[0],&token,1)==1 && token=='S');
        _exit(0);
    }
    close(ack[1]);close(start[0]);close(start[1]);
    char reply=0;
    CHECK(waitpid(parent,&status,0)==parent && !status);
    CHECK(read(ack[0],&reply,1)==1 && reply=='R' && !close(ack[0]));
    int fd=open("/var/tmp/slice",O_CREAT|O_RDWR|O_EXCL,0600);
    CHECK(fd>=0);
    int edges[]={63,64,127,128,191,192,255,256};
    fd_set set;
    FD_ZERO(&set);
    for (int i=0;i<8;i++) {
        CHECK(dup2(fd,edges[i])==edges[i]);
        FD_SET(edges[i],&set);
        fd_set out=set;
        struct timeval tv={0};
        CHECK(select(edges[i]+1,&out,NULL,NULL,&tv)==i+1);
        for (int j=0;j<=i;j++) CHECK(FD_ISSET(edges[j],&out));
    }
    CHECK(!close(128));
    struct timeval tv={0};
    CHECK(select(256,&set,NULL,NULL,&tv)==-1 && errno==EBADF);
    CHECK(!close(fd) && !unlink("/var/tmp/slice"));
    printf("SLICE PASS %ld parent lookups, alarm, reparent and select boundaries\n",count);
    return 0;
}
