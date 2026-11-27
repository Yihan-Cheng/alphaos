#include <arpa/inet.h>
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

int main(void) {
    alarm(25);
    signal(SIGPIPE, SIG_IGN);
    struct sockaddr_in addr = {.sin_family=AF_INET,.sin_port=htons(39020),.sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int listener=socket(AF_INET, SOCK_STREAM, 0);
    if (listener<0 || bind(listener,(void*)&addr,sizeof(addr)) || listen(listener,4)) return 1;
    int failures=0, graceful=0, resets=0;
    for (int i=0; i<16; i++) {
        int client=socket(AF_INET, SOCK_STREAM, 0);
        if (client<0 || connect(client,(void*)&addr,sizeof(addr))) return 2;
        int peer=accept(listener,NULL,NULL);
        char buf[8]={0};
        if (peer<0 || write(peer,"abc",3)!=3 || read(client,buf,3)!=3 || memcmp(buf,"abc",3)) return 3;
        close(peer);
        if (i%2) {
            (void)write(client,"z",1);
            usleep(30000);
        }
        errno=0;
        int n=read(client,buf,1);
        int err=errno;
        if (n==0) graceful++;
        else if (i%2 && n==-1 && err==ECONNRESET) resets++;
        else { printf("unexpected established read iter=%d rc=%d errno=%d\n",i,n,err); failures++; }
        errno=0;
        n=read(client,buf,1);
        if (n!=0) { printf("expected EOF again iter=%d rc=%d errno=%d\n",i,n,errno); failures++; }
        close(client);
    }
    close(listener);
    printf("STREAM_END iterations=16 graceful=%d resets=%d failures=%d\n",graceful,resets,failures);
    return failures!=0;
}
