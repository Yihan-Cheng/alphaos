// A successful write followed by close must survive a temporarily full peer.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { \
    printf("DRAIN FAIL line=%d errno=%d\n", __LINE__, errno); return 1; \
} } while (0)

int main(void) {
    setbuf(stdout, NULL);
    alarm(30);
    signal(SIGPIPE, SIG_IGN);
    struct sockaddr_in a = {
        .sin_family = AF_INET, .sin_port = htons(39024),
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK)
    };
    static unsigned char payload[384 * 1024], chunk[8191];
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(listener >= 0 && bind(listener, (void *)&a, sizeof a) == 0);
    CHECK(listen(listener, 8) == 0);
    for (int trial = 0; trial < 4; ++trial) {
        int tx = socket(AF_INET, SOCK_STREAM, 0);
        CHECK(tx >= 0 && connect(tx, (void *)&a, sizeof a) == 0);
        int rx = accept(listener, NULL, NULL);
        CHECK(rx >= 0);
        if (trial & 1) { int tmp = rx; rx = tx; tx = tmp; }
        for (size_t i = 0; i < sizeof payload; ++i) payload[i] = i * 43 + i / 4096 + trial;
        CHECK(fcntl(tx, F_SETFL, O_NONBLOCK) == 0);
        size_t sent = 0, got = 0;
        while (sent < sizeof payload) {
            ssize_t n = write(tx, payload + sent, sizeof payload - sent);
            if (n < 0 && errno == EAGAIN) break;
            CHECK(n > 0);
            sent += n;
        }
        CHECK(sent > 0);
        if (trial >= 2) CHECK(shutdown(tx, SHUT_WR) == 0);
        CHECK(close(tx) == 0);
        usleep(10000);
        CHECK(fcntl(rx, F_SETFL, O_NONBLOCK) == 0);
        int eof = 0;
        for (int tries = 0; tries < 160; ++tries) {
            ssize_t n = read(rx, chunk, sizeof chunk);
            if (n < 0 && errno == EAGAIN) { usleep(1000); continue; }
            if (n <= 0) { eof = n == 0; break; }
            CHECK(got + n <= sent && !memcmp(chunk, payload + got, n));
            got += n;
        }
        printf("DRAIN trial=%d sent=%zu got=%zu eof=%d\n", trial, sent, got, eof);
        CHECK(got == sent && eof);
        close(rx);
    }
    close(listener);
    puts("DRAIN PASS");
    return 0;
}
