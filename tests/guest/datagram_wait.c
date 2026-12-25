#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdatomic.h>
#include <unistd.h>
#include <pthread.h>
#include <sys/mman.h>
#include <sys/time.h>
#include <sys/socket.h>
#include <arpa/inet.h>
#include <string.h>
#define CHECK(x) do { if(!(x)){dprintf(1,"DGRAM FAIL %d errno=%d rc=%d err=%d\n",__LINE__,errno,rc,err);_exit(1);} }while(0)
static int fd,rc,err;
static char *buf;
static _Atomic int started;
static volatile sig_atomic_t caught;
static void expired(int sig){caught=sig;}
static void *receive(void *unused){
    started=1;
    rc=recv(fd,buf,32,0);err=errno;
    return NULL;
}
static pthread_t block(void){
    pthread_t tid;
    started=0;
    CHECK(!pthread_create(&tid,NULL,receive,NULL));
    while(!started) usleep(200);
    usleep(10000);
    return tid;
}
int main(void){
    alarm(15);
    fd=socket(AF_INET,SOCK_DGRAM,0);
    int tx=socket(AF_INET,SOCK_DGRAM,0);
    struct sockaddr_in dest={.sin_family=AF_INET,.sin_port=htons(39593),.sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    CHECK(fd>=0 && tx>=0 && bind(fd,(void *)&dest,sizeof dest)==0);
    CHECK(connect(tx,(void *)&dest,sizeof dest)==0);
    buf=mmap(NULL,4096,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(buf!=MAP_FAILED);
    CHECK(send(tx,"begin",5,0)==5 && recv(fd,buf,32,0)==5 && !memcmp(buf,"begin",5));
    struct sigaction action={.sa_handler=expired};
    sigemptyset(&action.sa_mask);
    CHECK(sigaction(SIGALRM,&action,NULL)==0);
    struct itimerval timer={.it_value={0,20000}};
    CHECK(setitimer(ITIMER_REAL,&timer,NULL)==0);
    CHECK(recv(fd,buf,32,0)==-1 && errno==EINTR && caught==SIGALRM);
    signal(SIGALRM,SIG_DFL);alarm(15);
    pthread_t tid=block();
    CHECK(send(tx,"",0,0)==0);
    CHECK(!pthread_join(tid,NULL) && rc==0);
    tid=block();
    CHECK(!mprotect(buf,4096,PROT_NONE));
    CHECK(send(tx,"later",5,0)==5);
    CHECK(!pthread_join(tid,NULL) && rc==-1 && err==EFAULT);
    CHECK(!mprotect(buf,4096,PROT_READ|PROT_WRITE));
    // Drain a retained datagram, if present, before replacing the descriptor.
    int n=recv(fd,buf,32,MSG_DONTWAIT);
    CHECK((n==-1 && errno==EAGAIN)||(n==5 && !memcmp(buf,"later",5)));
    int duplicate=dup(fd);
    int other=socket(AF_INET,SOCK_DGRAM,0);
    CHECK(duplicate>=0 && other>=0);
    tid=block();
    CHECK(dup2(other,fd)==fd);
    CHECK(send(tx,"old",3,0)==3);
    CHECK(!pthread_join(tid,NULL) && rc==3 && !memcmp(buf,"old",3));
    close(other);close(duplicate);close(tx);close(fd);
    puts("DGRAM PASS interrupted wait, empty message, remap, descriptor replacement");
    return 0;
}
