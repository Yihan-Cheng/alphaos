#define _GNU_SOURCE
#include <arpa/inet.h>
#include <unistd.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <sys/syscall.h>
#include <sys/socket.h>
#include <sys/mman.h>
#include <stdatomic.h>
#include <pthread.h>
#include <sched.h>
#include <time.h>
#include <string.h>
#define CHECK(x) do { if (!(x)) {printf("EXTRA FAIL line %d errno %d\n", __LINE__,errno); exit(1);} }while(0)
#define FX(a,op,val,arg2,b,mask) syscall(SYS_futex,(a),(op)|128,(val),(long)(arg2),(b),(mask))
static int a,b;
static atomic_int started,done;
static void *sleep_on_bit(void *p){
    unsigned bit=(uintptr_t)p;
    atomic_fetch_or(&started,bit);
    CHECK(!FX(&a,9,0,NULL,NULL,bit));
    atomic_fetch_or(&done,bit);
    return NULL;
}
static void waitready(unsigned bit){
    while(!(atomic_load(&started)&bit))sched_yield();
    for(int i=0;i<8;i++)sched_yield();
}
static void *timed(void *arg){
    struct timespec ts={0,100000000};
    atomic_fetch_or(&started,16);
    long rc=FX(&a,0,0,&ts,NULL,0);
    CHECK(rc==-1 && errno==ETIMEDOUT);
    return NULL;
}
static void timeout_after_move(void){
    pthread_t sleeper;
    CHECK(!pthread_create(&sleeper,NULL,timed,NULL));
    waitready(16);
    CHECK(FX(&a,3,0,1,&b,0)==1);
    // Sleep past the worker timeout so that join cannot add a waiter.
    struct timespec pause={0,150000000};
    CHECK(!nanosleep(&pause,NULL));
    CHECK(!pthread_join(sleeper,NULL));
    CHECK(!FX(&b,1,1,0,NULL,0));
    // Promote to a queue, move the timed waiter twice, then check that
    // timeout removes only that waiter and leaves the other one asleep.
    atomic_store(&started,0);
    atomic_store(&done,0);
    pthread_t other;
    CHECK(!pthread_create(&sleeper,NULL,timed,NULL));
    waitready(16);
    CHECK(!pthread_create(&other,NULL,sleep_on_bit,(void *)1));
    waitready(1);
    static int c;
    CHECK(FX(&a,3,0,1,&b,0)==1);
    CHECK(FX(&b,3,0,1,&c,0)==1);
    CHECK(!pthread_join(sleeper,NULL));
    CHECK(!atomic_load(&done));
    CHECK(!FX(&c,1,1,0,NULL,0));
    CHECK(FX(&a,1,1,0,NULL,0)==1);
    CHECK(!pthread_join(other,NULL)&&atomic_load(&done)==1);
    puts("REQUEUE PASS timed out at destination, no leftover waiter");
}
static void waits(void){
    pthread_t t[4];
    CHECK(!pthread_create(&t[0],NULL,sleep_on_bit,(void *)1));waitready(1);
    CHECK(!FX(&a,10,1,0,NULL,2));
    CHECK(FX(&a,3,0,1,&b,0)==1);
    CHECK(!FX(&a,1,1,0,NULL,0));
    CHECK(FX(&b,10,1,0,NULL,1)==1);
    CHECK(!pthread_join(t[0],NULL)&&atomic_load(&done)==1);
    for(int i=1;i<=3;i++){
        CHECK(!pthread_create(&t[i],NULL,sleep_on_bit,(void *)(uintptr_t)(1<<i)));waitready(1<<i);
    }
    CHECK(FX(&a,10,3,0,NULL,4)==1);
    CHECK(!pthread_join(t[2],NULL)&&atomic_load(&done)==5);
    CHECK(FX(&a,3,1,1,&b,0)==2);
    CHECK(!pthread_join(t[1],NULL)&&atomic_load(&done)==7);
    CHECK(FX(&b,1,1,0,NULL,0)==1);
    CHECK(!pthread_join(t[3],NULL)&&atomic_load(&done)==15);
    struct timespec ts={0,2000000};
    CHECK(FX(&a,0,0,&ts,NULL,0)==-1&&errno==ETIMEDOUT);
    CHECK(!FX(&a,1,1,0,NULL,0));
    puts("FUTEX PASS single, promotion, mask, FIFO, requeue, timeout");
}
static void buffers(void){
    unsigned char *p=mmap(NULL,6*4096,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(p!=MAP_FAILED);
    memset(p,0x43,6*4096);
    CHECK(!mprotect(p+4096,4096,PROT_NONE));
    CHECK(!mprotect(p+16384,4096,PROT_READ));
    int rx=socket(AF_INET,SOCK_DGRAM,0),tx=socket(AF_INET,SOCK_DGRAM,0);
    struct sockaddr_in addr={.sin_family=AF_INET,.sin_addr.s_addr=htonl(INADDR_LOOPBACK),.sin_port=htons(39964)};
    CHECK(rx>=0&&tx>=0&&!bind(rx,(void*)&addr,sizeof(addr)));
    CHECK(!connect(tx,(void*)&addr,sizeof(addr)));
    CHECK(!fcntl(rx,F_SETFL,O_NONBLOCK));
    for(int i=0;i<12;i++){
        int off=(i%2)*8192+137*i;
        memset(p+off,i,256);
        CHECK(send(tx,p+off,256,0)==256);
    }
    CHECK(send(tx,p+4096,256,0)==-1&&errno==EFAULT);
    struct sockaddr_in from;
    for(int i=0;i<12;i++){
        int off=12288+(i%2)*8192+i*161;
        socklen_t len=i&1?2:sizeof from;
        CHECK(recvfrom(rx,p+off,256,0,(void*)&from,&len)==256);
        CHECK(len==sizeof from&&from.sin_family==AF_INET);
        for(int j=0;j<256;j++)CHECK(p[off+j]==i);
        if(i==5) CHECK(recv(rx,p+16384,256,0)==-1&&errno==EFAULT);
    }
    CHECK(recv(rx,p,256,0)==-1&&errno==EAGAIN);
    CHECK(!close(rx)&&!close(tx)&&!munmap(p,6*4096));
    puts("SOCKET PASS rotating buffers, inaccessible gap, read-only destination, varying addr length");
}
int main(void){alarm(12);waits();buffers();timeout_after_move();return 0;}
