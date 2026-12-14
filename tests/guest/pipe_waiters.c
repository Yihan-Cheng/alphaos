#define _GNU_SOURCE
#include <assert.h>
#include <poll.h>
#include <sched.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void)
{
    int data[2], ready[2];
    assert(pipe(data) == 0 && pipe(ready) == 0);
    // Leave a timed-out poll registration ahead of two real readers.
    struct pollfd item = { .fd = data[0], .events = POLLIN };
    assert(poll(&item, 1, 0) == 0);
    pid_t children[2];
    for (int i = 0; i < 2; ++i) {
        children[i] = fork();
        assert(children[i] >= 0);
        if (!children[i]) {
            char c;
            close(data[1]);
            close(ready[0]);
            assert(write(ready[1], "r", 1) == 1);
            assert(read(data[0], &c, 1) == 1);
            _exit(c);
        }
    }
    close(ready[1]);
    char c;
    for (int i = 0; i < 2; ++i)
        assert(read(ready[0], &c, 1) == 1);
    sched_yield();
    assert(write(data[1], "AB", 2) == 2);
    int sum = 0;
    for (int i = 0; i < 2; ++i) {
        int status;
        assert(waitpid(children[i], &status, 0) == children[i]);
        assert(WIFEXITED(status));
        sum += WEXITSTATUS(status);
    }
    assert(sum == 'A' + 'B');
    close(data[1]);
    assert(read(data[0], &c, 1) == 0);
    puts("Pipe poll timeout, multiple readers and EOF passed");
    return 0;
}
