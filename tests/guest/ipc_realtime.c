// Run only inside a disposable guest. This test advances CLOCK_REALTIME.
#define _GNU_SOURCE
#include <assert.h>
#include <stdio.h>
#include <sys/msg.h>
#include <sys/shm.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

int main(void)
{
    struct timespec before, after, mono;
    struct timeval tv;
    struct msqid_ds msg;
    struct shmid_ds shm;
    struct { long type; char data; } buf = {1, 'X'};

    assert(!clock_gettime(CLOCK_REALTIME, &before));
    before.tv_sec += 3600;
    assert(!clock_settime(CLOCK_REALTIME, &before));
    assert(!syscall(SYS_gettimeofday, &tv, NULL));
    int q = msgget(IPC_PRIVATE, IPC_CREAT | 0600);
    assert(q >= 0);
    assert(!msgsnd(q, &buf, 1, 0));
    assert(msgrcv(q, &buf, 1, 1, 0) == 1);
    assert(!msgctl(q, IPC_STAT, &msg));
    assert(!msgctl(q, IPC_RMID, NULL));

    int id = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
    assert(id >= 0);
    void *addr = shmat(id, NULL, 0);
    assert(addr != (void *)-1);
    assert(!shmdt(addr));
    assert(!shmctl(id, IPC_STAT, &shm));
    assert(!shmctl(id, IPC_RMID, NULL));
    assert(!clock_gettime(CLOCK_REALTIME, &after));
    assert(!clock_gettime(CLOCK_MONOTONIC, &mono));
    assert(mono.tv_sec < before.tv_sec);
    time_t times[] = {tv.tv_sec, msg.msg_ctime, msg.msg_stime, msg.msg_rtime,
                      shm.shm_ctime, shm.shm_atime, shm.shm_dtime};
    for (unsigned i = 0; i < sizeof times / sizeof *times; ++i) {
        printf("timestamp %u = %lld, expected [%lld, %lld]\n", i,
               (long long)times[i], (long long)before.tv_sec, (long long)after.tv_sec);
        assert(times[i] >= before.tv_sec && times[i] <= after.tv_sec);
    }
    puts("IPC_REALTIME_PASS");
}
