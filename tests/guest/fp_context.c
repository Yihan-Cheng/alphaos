#define _GNU_SOURCE
#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>
#include <sched.h>
#include <time.h>

#ifdef __loongarch__
#define SET "movgr2fr.d $f10,%0"
#define GET "movfr2gr.d %0,$f10"
#define REG "$f10"
#else
#define SET "fmv.d.x fa0,%0"
#define GET "fmv.x.d %0,fa0"
#define REG "fa0"
#endif
static inline void set(unsigned long x) { __asm__ volatile(SET::"r"(x):REG); }
static inline unsigned long get(void) { unsigned long x; __asm__ volatile(GET:"=r"(x)); return x; }
static void change(int sig) { (void)sig; set(0x9988); }
int main(void) {
    struct sigaction sa = {.sa_handler = change};
    if (sigaction(SIGUSR1, &sa, NULL)) return 1;
    pid_t self = getpid();
    set(0x123456);
    if (kill(self, SIGUSR1)) return 2;
    unsigned long after = get();
    // Fork with a live register. Synchronize via wait so at least one other
    // task uses the register before this thread checks its own value.
    set(0xabc123);
    pid_t child = fork();
    if (!child) {
        unsigned long inherited = get();
        set(0x7788);
        _exit(inherited != 0xabc123);
    }
    int status;
    if (child < 0 || waitpid(child, &status, 0) != child) return 3;
    unsigned long parent = get();
    struct timespec a,b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    unsigned long sum = 0;
    for (int i=0; i<20000; ++i) {
        set(i);
        if (getpid() != self) return 4;
        sum += get();
    }
    clock_gettime(CLOCK_MONOTONIC, &b);
    long ns = (b.tv_sec-a.tv_sec)*1000000000L + b.tv_nsec-a.tv_nsec;
    printf("FP signal=%lx fork=%d parent=%lx sum=%lu ns/iteration=%ld\n",
        after, status, parent, sum, ns/20000);
    return after != 0x123456 || status || parent != 0xabc123 || sum != 199990000;
}
