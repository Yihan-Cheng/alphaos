#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef F_OFD_GETLK
#define F_OFD_GETLK 36
#define F_OFD_SETLK 37
#define F_OFD_SETLKW 38
#endif

#define CHECK(c) do { if (!(c)) { dprintf(1,"OFD FAIL line=%d errno=%d\n", __LINE__,errno); _exit(1); } } while(0)
static const char *path;
static volatile sig_atomic_t caught;
static void handler(int sig) { caught = sig; }

static int lock(int fd, int cmd, short kind, off_t start, off_t len) {
    struct flock f = { .l_type=kind, .l_whence=SEEK_SET, .l_start=start, .l_len=len };
    return fcntl(fd, cmd, &f);
}

enum { THREADS = 3, ROUNDS = 24, BLOCK = 4096 };
static void *append(void *arg) {
    int fd = open(path,O_RDWR);
    CHECK(fd >= 0);
    unsigned char buf[BLOCK];
    memset(buf,(intptr_t)arg,sizeof buf);
    for (int i=0;i<ROUNDS;i++) {
        CHECK(!lock(fd,F_OFD_SETLKW,F_WRLCK,0,1));
        CHECK(lseek(fd,0,SEEK_END)>=0);
        // Force the critical interleaving even without a timer interrupt.
        sched_yield();
        CHECK(write(fd,buf,BLOCK)==BLOCK);
        CHECK(!lock(fd,F_OFD_SETLKW,F_UNLCK,0,1));
        sched_yield();
    }
    CHECK(!close(fd));
    return NULL;
}

static void exercise(const char *name) {
    path = name;
    int a = open(path,O_CREAT|O_EXCL|O_RDWR,0600);
    int b = open(path,O_RDWR), alias = dup(a);
    CHECK(a>=0 && b>=0 && alias>=0);
    CHECK(!lock(a,F_OFD_SETLK,F_WRLCK,20,-10));
    struct flock f = {.l_type=F_RDLCK,.l_whence=SEEK_SET};
    CHECK(!fcntl(b,F_OFD_GETLK,&f) && f.l_type==F_WRLCK && f.l_start==10 && f.l_len==10 && f.l_pid==-1);
    CHECK(!lock(alias,F_OFD_SETLK,F_UNLCK,12,6));
    CHECK(!lock(b,F_OFD_SETLK,F_RDLCK,12,6));
    CHECK(lock(b,F_OFD_SETLK,F_RDLCK,18,1)==-1 && errno==EAGAIN);
    CHECK(!lock(b,F_OFD_SETLK,F_UNLCK,0,0));
    CHECK(!lock(alias,F_OFD_SETLK,F_WRLCK,12,6));
    f=(struct flock){.l_type=F_RDLCK};
    CHECK(!fcntl(b,F_OFD_GETLK,&f) && f.l_start==10 && f.l_len==10);
    CHECK(!close(a));
    CHECK(lock(b,F_OFD_SETLK,F_WRLCK,10,1)==-1 && errno==EAGAIN);

    // A signal must cancel the blocked operation without granting its lock.
    pid_t parent = getpid(), pid = fork();
    CHECK(pid>=0);
    if (!pid) { usleep(30000); _exit(kill(parent,SIGUSR1)!=0); }
    caught=0;
    CHECK(lock(b,F_OFD_SETLKW,F_WRLCK,10,1)==-1 && errno==EINTR && caught==SIGUSR1);
    int status;
    CHECK(waitpid(pid,&status,0)==pid && status==0);
    CHECK(lock(b,F_OFD_SETLK,F_WRLCK,10,1)==-1 && errno==EAGAIN);

    // Last close in the parent must wake the child, even though both had
    // inherited the lock owner. Neither the pipe nor waitpid owns the lock.
    int ready[2]; CHECK(!pipe(ready));
    pid=fork(); CHECK(pid>=0);
    if (!pid) {
        CHECK(!close(alias));
        CHECK(lock(b,F_OFD_SETLK,F_WRLCK,10,1)==-1 && errno==EAGAIN);
        CHECK(write(ready[1],"r",1)==1);
        CHECK(!lock(b,F_OFD_SETLKW,F_WRLCK,10,1));
        CHECK(!lock(b,F_OFD_SETLK,F_UNLCK,0,0));
        _exit(0);
    }
    char marker;
    CHECK(!close(ready[1]) && read(ready[0],&marker,1)==1 && marker=='r');
    usleep(30000);
    CHECK(!close(alias));
    CHECK(waitpid(pid,&status,0)==pid && status==0);
    CHECK(!close(ready[0]));
    int ro=open(path,O_RDONLY);
    CHECK(ro>=0 && lock(ro,F_OFD_SETLK,F_WRLCK,0,1)==-1 && errno==EBADF);
    CHECK(!lock(ro,F_OFD_SETLK,F_RDLCK,0,0));
    CHECK(!lock(b,F_OFD_SETLK,F_RDLCK,0,0));
    CHECK(!close(ro) && !lock(b,F_OFD_SETLK,F_UNLCK,0,0));

    // A new inode at the same pathname must not inherit the old lock.
    CHECK(!lock(b,F_OFD_SETLK,F_WRLCK,0,0));
    CHECK(!unlink(path));
    int fresh=open(path,O_CREAT|O_EXCL|O_RDWR,0600);
    CHECK(fresh>=0 && !lock(fresh,F_OFD_SETLK,F_WRLCK,0,0));
    CHECK(!close(b));
    b=fresh;
    CHECK(!lock(b,F_OFD_SETLK,F_UNLCK,0,0));

    pthread_t threads[THREADS];
    for (intptr_t i=0;i<THREADS;i++) CHECK(!pthread_create(&threads[i],NULL,append,(void *)(i+1)));
    for (int i=0;i<THREADS;i++) CHECK(!pthread_join(threads[i],NULL));
    unsigned char buf[BLOCK];
    int counts[THREADS]={0};
    CHECK(lseek(b,0,SEEK_END)==THREADS*ROUNDS*BLOCK && lseek(b,0,SEEK_SET)==0);
    for (int i=0;i<THREADS*ROUNDS;i++) {
        CHECK(read(b,buf,BLOCK)==BLOCK && buf[0]>=1 && buf[0]<=THREADS);
        for (int j=1;j<BLOCK;j++) CHECK(buf[j]==buf[0]);
        counts[buf[0]-1]++;
    }
    for (int i=0;i<THREADS;i++) CHECK(counts[i]==ROUNDS);
    CHECK(!close(b) && !unlink(path));
    printf("OFD %s: %d blocks, split/merge, shared read, dup/fork, EINTR, last close\n",name,THREADS*ROUNDS);
}

int main(void) {
    alarm(40);
    struct sigaction action = {.sa_handler=handler};
    sigemptyset(&action.sa_mask);
    CHECK(!sigaction(SIGUSR1,&action,NULL));
    exercise("/tmp/alpha-ofd-smoke");
    exercise("/musl/alpha-ofd-smoke");
    puts("OFD PASS");
    return 0;
}
