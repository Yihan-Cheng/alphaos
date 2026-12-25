#define _GNU_SOURCE
#include <signal.h>
#include <stdio.h>
#include <unistd.h>
#include <errno.h>
#include <pthread.h>
#include <sys/syscall.h>
#include <stdint.h>
#include <stddef.h>
#define CHECK(c) do { if (!(c)) { dprintf(1,"QUEUE FAIL %d errno %d\n",__LINE__,errno); _exit(1); } } while(0)
static volatile sig_atomic_t state;
static void nested(int sig) {
    if (sig == SIGUSR2) {
        state = state == 1 ? 2 : -1;
    } else {
        state = 1;
        if (kill(getpid(), SIGUSR2) || state != 2) _exit(3);
        state = 3;
    }
}
struct node { unsigned owner; void *next; };
struct head { void *next; long offset; void *pending; };
static struct node held, acquiring;
static struct head list;
static void *worker(void *arg) {
    held.owner = acquiring.owner = syscall(SYS_gettid);
    held.next = &list;
    list.next = &held.next;
    list.offset = -(long)offsetof(struct node,next);
    list.pending = &acquiring.next;
    CHECK(!syscall(SYS_set_robust_list,&list,sizeof(list)));
    // Keep the registered head independent of libc's private robust list.
    return arg;
}
int main(void) {
    alarm(12);
    sigset_t mask,old,pending,part;
    sigemptyset(&mask);
    sigaddset(&mask,SIGUSR1);sigaddset(&mask,SIGUSR2);
    CHECK(!sigprocmask(SIG_BLOCK,&mask,&old));
    CHECK(!kill(getpid(),SIGUSR1) && !kill(getpid(),SIGUSR1));
    CHECK(!sigpending(&pending) && sigismember(&pending,SIGUSR1));
    CHECK(!kill(getpid(),SIGUSR2));
    sigemptyset(&part);sigaddset(&part,SIGUSR2);
    CHECK(sigwaitinfo(&part,NULL)==SIGUSR2);
    CHECK(sigwaitinfo(&mask,NULL)==SIGUSR1);
    CHECK(!sigpending(&pending) && !sigismember(&pending,SIGUSR1));
    CHECK(!kill(getpid(),SIGUSR2) && sigwaitinfo(&mask,NULL)==SIGUSR2);
    CHECK(!sigprocmask(SIG_SETMASK,&old,NULL));
    struct sigaction sa={.sa_handler=nested};
    sigemptyset(&sa.sa_mask);
    CHECK(!sigaction(SIGUSR1,&sa,NULL) && !sigaction(SIGUSR2,&sa,NULL));
    for (int i=0;i<64;i++) {
        state=0;
        CHECK(!kill(getpid(),SIGUSR1) && state==3);
    }
    puts("QUEUE PASS singleton, duplicate, ordered selection, 64 nested returns");
    pthread_t thread;
    CHECK(!pthread_create(&thread,NULL,worker,NULL));
    CHECK(!pthread_join(thread,NULL));
    CHECK(held.owner==0x40000000 && acquiring.owner==0x40000000);
    puts("ROBUST PASS registered and pending owner death, signed offset");
}
