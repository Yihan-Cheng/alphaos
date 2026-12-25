#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#define CHECK(c) do{if(!(c)){dprintf(1,"POLL FAIL line=%d errno=%d\n",__LINE__,errno);_exit(1);}}while(0)
int main(void) {
    int p[2],status;
    alarm(10);
    CHECK(!pipe(p));
    char *m=mmap(NULL,8192,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(m!=MAP_FAILED && !mprotect(m+4096,4096,PROT_NONE));
    struct pollfd *q=(void*)(m+4096-5*sizeof(*q));
    q[0]=(struct pollfd){-1,POLLIN,9};
    q[1]=(struct pollfd){p[0],POLLIN,9};
    q[2]=(struct pollfd){p[1],POLLOUT,9};
    q[3]=q[1];
    q[4]=(struct pollfd){1999,0,9};
    CHECK(poll(q,5,0)==2 && !q[0].revents && !q[1].revents && !q[3].revents);
    CHECK(q[2].revents==POLLOUT && q[4].revents==POLLNVAL);
    CHECK(poll(q+1,1,0)==0 && !q[1].revents);
    CHECK(poll(q,6,0)==-1 && errno==EFAULT);
    struct timespec bad={0,1000000000};
    CHECK(syscall(SYS_ppoll,q,5,&bad,0,8)==-1 && errno==EINVAL);
    int pid=fork();CHECK(pid>=0);
    if(!pid){usleep(5000);CHECK(write(p[1],"x",1)==1);_exit(0);}
    CHECK(poll(q+1,1,3000)==1 && q[1].revents==POLLIN);
    CHECK(waitpid(pid,&status,0)==pid && !status);
    CHECK(poll(q,5,50)==4 && q[1].revents==POLLIN && q[3].revents==POLLIN);
    CHECK(!mprotect(m,4096,PROT_READ) && poll(q,5,0)==-1 && errno==EFAULT);
    CHECK(!mprotect(m,4096,PROT_READ|PROT_WRITE) && !close(p[1]));
    CHECK(poll(q,5,0)==4 && q[2].revents==POLLNVAL && (q[1].revents&POLLHUP));
    char c;
    CHECK(read(p[0],&c,1)==1 && c=='x');
    q[1].events=0;
    CHECK(poll(q+1,1,0)==1 && q[1].revents==POLLHUP);
    puts("POLL PASS duplicates, negative, invalid, wake, guard page, HUP and EFAULT");
}
