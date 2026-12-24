#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("UDP FAIL line %d errno %d\n", __LINE__, errno); return 1; } } while (0)

static unsigned char tx[65536], rx[65536];
static const int sizes[] = {1, 63, 64, 65, 1460, 2048, 2049, 32768, 65507};

int main(void) {
    alarm(5);
    struct sockaddr_in addr = {.sin_family=AF_INET, .sin_port=htons(39818),
                               .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int r = socket(AF_INET, SOCK_DGRAM, 0), w = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(r >= 0 && w >= 0 && !bind(r,(void *)&addr,sizeof(addr)));
    CHECK(!connect(w,(void *)&addr,sizeof(addr)));
    for (int i=0; i<sizeof tx; ++i) tx[i] = (i*17u)>>5;
    CHECK(write(w,tx,65508) == -1 && errno == EMSGSIZE);
    for (int pass=0; pass<2; ++pass) {
        int count = pass ? 36 : 96;
        for (int i=0; i<count; ++i) {
            int n = sizes[i % (pass ? 9 : 6)];
            tx[0] = i;
            CHECK(write(w,tx,n) == n);
        }
        for (int i=0; i<count; ++i) {
            int n = sizes[i % (pass ? 9 : 6)];
            int cap = i % 7 ? n : 1;
            rx[cap] = 0xa5;
            CHECK(read(r,rx,cap) == cap);
            CHECK(rx[0] == i && rx[cap] == 0xa5 && !memcmp(tx+1,rx+1,cap-1));
        }
    }
    CHECK(!fcntl(r,F_SETFL,O_NONBLOCK));
    CHECK(sendto(w,tx,64,0,(void *)&addr,2)==-1 && errno==EINVAL);
    for (int i=0; i<130; ++i) {
        int off = (i>>1)&1;
        tx[off] = i;
        ssize_t n = (i&1) ? send(w,tx+off,64,0) :
            sendto(w,tx+off,64,0,(void *)&addr,sizeof(addr));
        CHECK(n==64 && recv(r,rx+off,64,0)==64);
        CHECK(!memcmp(tx+off,rx+off,64));
    }
    CHECK(read(r,rx,sizeof rx) == -1 && (errno == EAGAIN || errno == EWOULDBLOCK));
    CHECK(!close(w) && !close(r));
    puts("UDP PASS 262 ordered datagrams, send/sendto, truncation, burst yield and EMSGSIZE");
    return 0;
}
