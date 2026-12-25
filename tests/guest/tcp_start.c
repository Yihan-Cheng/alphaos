#include <arpa/inet.h>
#include <errno.h>
#include <stdio.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("TCP START FAIL line %d errno %d\n", __LINE__, errno); return 1; } } while (0)
int main(void) {
    alarm(5);
    struct sockaddr_in addr = {.sin_family=AF_INET, .sin_port=htons(39817),
                               .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    int sync[2];
    CHECK(pipe(sync) == 0);
    pid_t server = fork();
    CHECK(server >= 0);
    if (!server) {
        int s = socket(AF_INET, SOCK_STREAM, 0);
        CHECK(s >= 0 && !bind(s, (void *)&addr, sizeof(addr)));
        CHECK(write(sync[1], "x", 1) == 1);
        // Deliberately exceed the previous fixed two-millisecond retry.
        usleep(8000);
        CHECK(!listen(s, 4));
        int peer = accept(s, NULL, NULL);
        CHECK(peer >= 0 && write(peer, "y", 1) == 1);
        close(peer);
        close(s);
        _exit(0);
    }
    char ch;
    int client = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(client >= 0 && read(sync[0], &ch, 1) == 1 && ch == 'x');
    CHECK(!connect(client, (void *)&addr, sizeof(addr)));
    CHECK(read(client, &ch, 1) == 1 && ch == 'y');
    close(client);
    int status;
    CHECK(waitpid(server,&status,0) == server && status == 0);
    client = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(client >= 0);
    CHECK(connect(client, (void *)&addr, sizeof(addr)) == -1 && errno == ECONNREFUSED);
    close(client);
    puts("TCP START PASS delayed listen and closed port");
    return 0;
}
