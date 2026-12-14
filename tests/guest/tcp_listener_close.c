#include <arpa/inet.h>
#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <sys/socket.h>
#include <unistd.h>

#define CHECK(expr) do { \
    if (!(expr)) { \
        printf("FAIL line %d errno %d %s\n", __LINE__, errno, #expr); \
        return 1; \
    } \
} while (0)

int main(void) {
    alarm(25);
    struct sockaddr_in addr = {
        .sin_family = AF_INET,
        .sin_addr.s_addr = htonl(INADDR_LOOPBACK),
        .sin_port = htons(30017),
    };
    // Reopen the same listener after both a reset and an accepted connection.
    for (int phase = 0; phase < 3; ++phase) {
        int listener = socket(AF_INET, SOCK_STREAM, 0);
        int client = socket(AF_INET, SOCK_STREAM, 0);
        CHECK(listener >= 0 && client >= 0);
        CHECK(bind(listener, (void *)&addr, sizeof addr) == 0);
        CHECK(listen(listener, 8) == 0);
        CHECK(connect(client, (void *)&addr, sizeof addr) == 0);
        int peer = phase == 1 ? accept(listener, NULL, NULL) : -1;
        CHECK(close(listener) == 0);
        char ch;
        if (phase == 1) {
            CHECK(peer >= 0);
            CHECK(write(peer, "x", 1) == 1);
            CHECK(read(client, &ch, 1) == 1 && ch == 'x');
            CHECK(close(peer) == 0);
        } else {
            struct pollfd p = {.fd = client, .events = POLLIN};
            CHECK(poll(&p, 1, 100) == 1);
            CHECK(read(client, &ch, 1) == -1 && errno == ECONNRESET);
            CHECK(read(client, &ch, 1) == 0);
        }
        CHECK(close(client) == 0);
    }
    puts("listener PASS");
    return 0;
}
