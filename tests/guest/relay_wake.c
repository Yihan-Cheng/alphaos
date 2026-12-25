#define _GNU_SOURCE
#include <unistd.h>
#include <sched.h>
#include <signal.h>
#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <stdint.h>
#include <sys/time.h>
#define C(c) do { if(!(c)){ dprintf(1,"WAKE FAIL pid=%d line=%d rc=%d\n",getpid(), __LINE__, errno);_exit(2);} }while(0)
enum { N=13, K=401 };
static volatile sig_atomic_t interrupts=0;
static void on_alarm(int sig){interrupts++;}
static void sendtofd(int fd,uint32_t token){
    int r;
    do {r=write(fd,&token,sizeof token);} while(r<0 && errno==EINTR);
    C(r==sizeof token);
}
static uint32_t getfromfd(int fd){
    struct pollfd p={fd,POLLIN,0};
    int r;
    do{r=poll(&p,1,500);}while(r<0 && errno==EINTR);
    C(r==1 && (p.revents&POLLIN));
    uint32_t token;
    do {r=read(fd,&token,sizeof token);}while(r<0 && errno==EINTR);
    C(r==sizeof token);
    return token;
}
int main(){
    int pipes[N+1][2]; pid_t pid[N];
    for(int i=0;i<=N;i++) C(pipe(pipes[i])==0);
    for(int i=0;i<N;i++){
        pid[i]=fork();C(pid[i]>=0);
        if(!pid[i]){
            for(int j=0;j<=N;j++){
                if(j!=i)close(pipes[j][0]);
                if(j!=i+1)close(pipes[j][1]);
            }
            for(int j=0;j<K;j++){
                uint32_t token=getfromfd(pipes[i][0]);
                C(token==j*N+i);
                if(((token+i)&3)==0) C(sched_yield()==0);
                sendtofd(pipes[i+1][1],token+1);
            }
            _exit(0);
        }
    }
    for(int j=0;j<=N;j++){
        if(j!=N)close(pipes[j][0]);
        if(j!=0)close(pipes[j][1]);
    }
    struct sigaction sa={.sa_handler=on_alarm};
    C(!sigaction(SIGALRM,&sa,NULL));
    struct itimerval timer = {{0,5000},{0,5000}};
    C(!setitimer(ITIMER_REAL,&timer,NULL));
    for(int j=0;j<K;j++){
        sendtofd(pipes[0][1],j*N);
        C(getfromfd(pipes[N][0])==(j+1)*N);
    }
    timer=(struct itimerval){0};
    C(!setitimer(ITIMER_REAL,&timer,NULL));
    for(int i=N-1;i>=0;i--){
        int status=-1, r;
        do{r=waitpid(pid[i],&status,0);}while(r<0 && errno==EINTR);
        C(r==pid[i] && status==0);
    }
    C(interrupts>0);
    char eof; C(read(pipes[N][0],&eof,1)==0);
    printf("WAKE PASS %d relays, %d signals, %d exits + EOF\n",N*K,interrupts,N);
}
