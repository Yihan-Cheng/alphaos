#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { dprintf(1, "SIGPAGE FAIL line %d errno %d\n", __LINE__, errno); _exit(1); } } while (0)
static volatile sig_atomic_t delivered;
static void first(int signo) { delivered = signo; }
static void second(int signo) { delivered = -signo; }

static long exchange(const uint64_t *in, uint64_t *out) {
    return syscall(SYS_rt_sigprocmask, SIG_SETMASK, in, out, sizeof(*out));
}

static void *change_in_sibling(void *ignored) {
    struct sigaction next = { .sa_handler = second }, prior;
    CHECK(!sigaction(SIGUSR1, &next, &prior) && prior.sa_handler == first);
    return NULL;
}

int main(void) {
    enum { PAGE = 4096 };
    uint64_t *page = mmap(NULL, PAGE, PROT_READ | PROT_WRITE,
                          MAP_ANONYMOUS | MAP_PRIVATE, -1, 0);
    CHECK(page != MAP_FAILED);
    uint64_t a = UINT64_C(1) << (SIGUSR2 - 1), b = UINT64_C(1) << (SIGUSR1 - 1);
    uint64_t saved, got;
    CHECK(!exchange(&a, &saved));
    page[0] = b;
    CHECK(!exchange(page, page + 1) && page[1] == a);
    CHECK(!exchange(page + 1, page + 1) && page[1] == b);
    CHECK(!mprotect(page, PAGE, PROT_READ));
    CHECK(exchange(page, page + 1) == -1 && errno == EFAULT);
    CHECK(!exchange(NULL, &got) && got == a && page[1] == b);
    CHECK(!mprotect(page, PAGE, PROT_NONE));
    CHECK(exchange(page, NULL) == -1 && errno == EFAULT);
    CHECK(!mprotect(page, PAGE, PROT_READ | PROT_WRITE));
    CHECK(!exchange(page, page + 1) && page[1] == a);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        CHECK(!exchange(page + 1, page + 1) && page[1] == b);
        CHECK(!exchange(NULL, &got) && got == a);
        _exit(0);
    }
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && status == 0 && page[1] == a);
    CHECK(!exchange(&saved, &got) && got == b);
    CHECK(!munmap(page, PAGE));
    CHECK(exchange(NULL, page) == -1 && errno == EFAULT);

    // Repeated operations use distinct words on a single stack page.
    struct sigaction acts[2] __attribute__((aligned(PAGE))) = {{ .sa_handler = first }};
    for (int i = 0; i != 32; ++i) {
        CHECK(!sigaction(SIGUSR1, acts, acts + 1));
        if (i) CHECK(acts[1].sa_handler == first);
    }
    CHECK(!raise(SIGUSR1) && delivered == SIGUSR1);
    pthread_t worker;
    CHECK(!pthread_create(&worker, NULL, change_in_sibling, NULL));
    CHECK(!pthread_join(worker, NULL));
    CHECK(!sigaction(SIGUSR1, NULL, acts + 1) && acts[1].sa_handler == second);
    CHECK(!raise(SIGUSR1) && delivered == -SIGUSR1);
    puts("SIGPAGE PASS same-page input/output, revocation, COW, unmap and group delivery");
    return 0;
}
