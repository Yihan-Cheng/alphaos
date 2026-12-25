#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("TCP PRESSURE FAIL line %d errno %d\n", __LINE__, errno); exit(1); } } while (0)
static unsigned char tx[4096], rx[16384];

int main(void) {
    alarm(20);
    struct sockaddr_in addr = {.sin_family=AF_INET, .sin_port=htons(39141),
                               .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int l=socket(AF_INET,SOCK_STREAM,0), c=socket(AF_INET,SOCK_STREAM,0);
    CHECK(l>=0 && c>=0 && !bind(l,(void*)&addr,sizeof addr) && !listen(l,2));
    CHECK(!connect(c,(void*)&addr,sizeof addr));
    int r=accept(l,NULL,NULL);
    CHECK(r>=0 && !close(l));
    // Fill the queue with no receiver. Leave one byte for a short send.
    enum { CAP=1024*1024, BLOCK=997, N=2400 };
    memset(tx,0x75,sizeof tx);
    for(int i=0; i<CAP/4096-1; i++) CHECK(send(c,tx,4096,0)==4096);
    CHECK(send(c,tx,4095,0)==4095);
    CHECK(send(c,tx,16,MSG_DONTWAIT)==1);
    CHECK(send(c,tx,16,MSG_DONTWAIT)==-1 && errno==EAGAIN);
    pid_t pid=fork();
    CHECK(pid>=0);
    if(!pid){
        close(c);
        int got=0;
        usleep(1500);
        for(;;) {
            int n=recv(r,rx,sizeof rx,0);
            CHECK(n>=0);
            if(!n) break;
            for(int i=0; i<n; i++,got++)
                CHECK(rx[i]==(got<CAP ? 0x75 : (unsigned char)((got-CAP)/BLOCK)));
        }
        CHECK(got==CAP+BLOCK*N);
        close(r);
        _exit(0);
    }
    close(r);
    int partial=0;
    for(int i=0; i<N; i++) {
        memset(tx,i,BLOCK);
        int done=0;
        while(done<BLOCK) {
            int n=send(c,tx+done,BLOCK-done,0);
            CHECK(n>0);
            done+=n;
            partial+=(done<BLOCK);
        }
    }
    int status;
    CHECK(!shutdown(c,SHUT_WR) && !close(c) && waitpid(pid,&status,0)==pid && status==0);
    printf("TCP PRESSURE PASS %d bytes partial=%d nonblocking tail=1 and EAGAIN\n", CAP+BLOCK*N,partial);
    return partial!=0;
}
