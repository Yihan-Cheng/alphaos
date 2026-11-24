/* Pin the controller and children to one CPU for the priority-order check. */
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int set_policy(pid_t tid, int policy, int priority)
{
    struct sched_param param = { .sched_priority = priority };
    return syscall(SYS_sched_setscheduler, tid, policy, &param);
}

static int check_policy(int policy, int priority)
{
    struct sched_param param = { .sched_priority = -777 };
    long reported = syscall(SYS_sched_getscheduler, 0);
    long rc = syscall(SYS_sched_getparam, 0, &param);
    return reported == policy && rc == 0 && param.sched_priority == priority;
}

static int check_affinity(void)
{
    unsigned long available = 0;
    if (syscall(SYS_sched_getaffinity, 0, sizeof(available), &available) < 0 || !available)
        return 1;
    for (unsigned int cpu = 0; cpu < sizeof(available) * 8; ++cpu) {
        unsigned long target = 1UL << cpu;
        if (!(available & target)) continue;
        unsigned int actual = ~0U;
        if (syscall(SYS_sched_setaffinity, 0, sizeof(target), &target) ||
            syscall(SYS_getcpu, &actual, NULL, NULL) || actual != cpu)
            return 1;
    }
    printf("AFFINITY_OK mask=%lx\n", available);
    unsigned long first = available & -available;
    return syscall(SYS_sched_setaffinity, 0, sizeof(first), &first) != 0;
}

int main(void)
{
    if (check_affinity()) return 14;
    struct sched_param param = { .sched_priority = -777 };
    errno = 0;
    int policy = sched_getscheduler(0);
    int policy_errno = errno;
    errno = 0;
    int rc = sched_getparam(0, &param);
    printf("LIBC policy=%d errno=%d getparam=%d errno=%d priority=%d\n",
           policy, policy_errno, rc, errno, param.sched_priority);
    if (!check_policy(SCHED_OTHER, 0) || set_policy(0, SCHED_FIFO, 99) ||
        !check_policy(SCHED_FIFO, 99))
        return 1;
    param.sched_priority = 100;
    errno = 0;
    if (syscall(SYS_sched_setparam, 0, &param) != -1 || errno != EINVAL ||
        !check_policy(SCHED_FIFO, 99))
        return 2;

    int events[2], gates[4][2];
    pid_t children[4];
    const int priorities[] = { 0, 10, 70, 40 };
    if (pipe(events)) return 3;
    for (int i = 0; i < 4; ++i) {
        if (pipe(gates[i])) return 4;
        children[i] = fork();
        if (children[i] == -1) return 5;
        if (children[i] == 0) {
            char token;
            close(gates[i][1]);
            if (read(gates[i][0], &token, 1) != 1) _exit(6);
            token = '0' + i;
            _exit(write(events[1], &token, 1) == 1 ? 0 : 7);
        }
        close(gates[i][0]);
        if (set_policy(children[i], priorities[i] ? SCHED_FIFO : SCHED_OTHER, priorities[i]))
            return 8;
    }
    for (int i = 0; i < 4; ++i) {
        if (write(gates[i][1], "x", 1) != 1) return 9;
        close(gates[i][1]);
    }
    if (set_policy(0, SCHED_OTHER, 0) || !check_policy(SCHED_OTHER, 0)) return 10;
    close(events[1]);
    char order[5] = {0};
    for (int i = 0; i < 4; ++i)
        if (read(events[0], &order[i], 1) != 1) return 11;
    printf("RUN_ORDER %s expected 2310\n", order);
    for (int i = 0; i < 4; ++i) {
        int status;
        if (waitpid(children[i], &status, 0) != children[i] || status != 0) return 12;
    }
    if (order[0] != '2' || order[1] != '3' || order[2] != '1' || order[3] != '0') return 13;
    puts("SCHED_RT_PASS");
    return 0;
}
