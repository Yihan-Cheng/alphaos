// Timer expiry during a context switch must not starve a runnable process.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/select.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { \
    printf("SLICE FAIL line=%d errno=%d\n", __LINE__, errno); exit(1); \
} } while (0)

enum { WORKERS = 4 };
struct shared {
    volatile unsigned release;
    volatile unsigned polls[WORKERS];
};

int main(void) {
    setbuf(stdout, NULL);
    alarm(30);
    struct shared *s = mmap(NULL, sizeof *s, PROT_READ | PROT_WRITE,
                            MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CHECK(s != MAP_FAILED);
    pid_t children[WORKERS];
    for (int i = 0; i < WORKERS; i++) {
        children[i] = fork();
        CHECK(children[i] >= 0);
        if (!children[i]) {
            alarm(25);
            while (!s->release) {
                struct timespec timeout = { .tv_nsec = 1000 };
                CHECK(pselect(0, NULL, NULL, NULL, &timeout, NULL) == 0);
                s->polls[i]++;
            }
            _exit(0);
        }
        // Stay runnable while the workers repeatedly wake one another.
        for (volatile unsigned step = 0; step < 250000; ++step) {}
    }
    for (int i = 0; i < WORKERS; i++)
        while (s->polls[i] < 8) {}
    s->release = 1;
    for (int i = 0; i < WORKERS; i++) {
        int status;
        CHECK(waitpid(children[i], &status, 0) == children[i] && status == 0);
    }
    printf("SLICE PASS polls=%u,%u,%u,%u\n", s->polls[0], s->polls[1],
           s->polls[2], s->polls[3]);
    CHECK(munmap(s, sizeof *s) == 0);
    return 0;
}
