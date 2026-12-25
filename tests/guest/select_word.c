#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#define CHECK(c) do { if (!(c)) { dprintf(1,"SELECT FAIL line=%d errno=%d\n",__LINE__,errno);_exit(1); } } while(0)
#define BIT(fd) (UINT64_C(1)<<(fd))
int main(void) {
    int p[2],status;
    alarm(10);
    int f=open("/var/tmp/select-word",O_RDWR|O_CREAT|O_EXCL,0600);
    CHECK(f>=0 && !pipe(p) && dup2(p[0],63)==63 && p[1]<61);
    uint64_t *map=mmap(NULL,8192,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(map!=MAP_FAILED && !mprotect(map+512,4096,PROT_NONE));
    uint64_t *r=map+511, *w=map+510, zero[2]={0}, mask[2]={0,8};
    *r=BIT(f)|BIT(63); *w=BIT(f)|BIT(p[1]);
    CHECK(syscall(SYS_pselect6,64,r,w,0,zero,mask)==3);
    CHECK(*r==BIT(f) && *w==(BIT(f)|BIT(p[1])));
    *r=BIT(63);
    CHECK(syscall(SYS_pselect6,63,r,0,0,zero,0)==0 && *r==0);
    *r=BIT(63); *w=BIT(62); errno=0;
    CHECK(syscall(SYS_pselect6,64,r,w,0,zero,0)==-1 && errno==EBADF);
    CHECK(*r==BIT(63) && *w==BIT(62));
    pid_t pid=fork(); CHECK(pid>=0);
    if(!pid){usleep(2000);CHECK(write(p[1],"Q",1)==1);_exit(0);}
    *w=0;
    CHECK(syscall(SYS_pselect6,64,r,w,0,0,mask)==1 && *r==BIT(63) && !*w);
    CHECK(waitpid(pid,&status,0)==pid && !status);
    char b; CHECK(read(63,&b,1)==1 && b=='Q');
    CHECK(!close(p[1]) && syscall(SYS_pselect6,64,r,w,0,zero,0)==1 && *r==BIT(63));
    CHECK(!unlink("/var/tmp/select-word"));
    puts("SELECT WORD PASS fd 63, mixed sets, double count, EBADF, pipe wake and EOF");
}
