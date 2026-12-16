#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <unistd.h>

#define CHECK(expr) do {                                                       \
    if (!(expr)) {                                                             \
        fprintf(stderr, "MASK FAIL line %d errno %d\n", __LINE__, errno);     \
        return 1;                                                              \
    }                                                                          \
} while (0)

static volatile sig_atomic_t deliveries;
static volatile sig_atomic_t last_signal;

static void caught(int signo)
{
    last_signal = signo;
    ++deliveries;
}

int main(void)
{
    const int realtime = SIGRTMIN + 2;
    const int expected[] = {SIGUSR1, realtime, realtime};
    struct sigaction action = {.sa_handler = caught};
    sigset_t blocked, original, temporary, current;
    pid_t self = getpid();

    CHECK(realtime <= SIGRTMAX);
    CHECK(sigemptyset(&action.sa_mask) == 0);
    CHECK(sigaction(realtime, &action, NULL) == 0);
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
    CHECK(sigemptyset(&blocked) == 0);
    CHECK(sigaddset(&blocked, SIGUSR1) == 0);
    CHECK(sigaddset(&blocked, realtime) == 0);
    CHECK(sigprocmask(SIG_BLOCK, &blocked, &original) == 0);
    temporary = original;
    CHECK(sigdelset(&temporary, SIGUSR1) == 0);
    CHECK(sigdelset(&temporary, realtime) == 0);

    // Standard signals take precedence. The two real-time signals must
    // remain distinct, including when the standard queue becomes empty.
    CHECK(kill(self, realtime) == 0);
    CHECK(kill(self, realtime) == 0);
    CHECK(kill(self, SIGUSR1) == 0);
    CHECK(deliveries == 0);
    for (size_t i = 0; i < sizeof expected / sizeof expected[0]; ++i) {
        errno = 0;
        CHECK(sigsuspend(&temporary) == -1 && errno == EINTR);
        CHECK(deliveries == (sig_atomic_t)(i + 1));
        CHECK(last_signal == expected[i]);
        CHECK(sigprocmask(SIG_SETMASK, NULL, &current) == 0);
        CHECK(sigismember(&current, SIGUSR1) == 1);
        CHECK(sigismember(&current, realtime) == 1);
    }
    CHECK(sigprocmask(SIG_SETMASK, &original, NULL) == 0);
    puts("MASK PASS");
    return 0;
}
