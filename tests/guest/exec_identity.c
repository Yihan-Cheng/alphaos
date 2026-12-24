// Require a new executable image to return a token through an inherited
// descriptor. Timing a fork or seeing the shell exit alone cannot pass.
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("EXEC FAIL line %d errno %d\n", __LINE__, errno); return 1; } } while (0)

int main(int argc, char **argv) {
    if (argc == 3 && !strcmp(argv[1], "reply"))
        return write(STDOUT_FILENO,argv[2],strlen(argv[2])) == (ssize_t)strlen(argv[2]) ? 42 : 43;
    alarm(10);
    for (int i = 0; i < 64; ++i) {
        int fds[2], status;
        char expected[32], buf[40], command[96];
        snprintf(expected,sizeof expected,"child-%d",i);
        snprintf(command,sizeof command,"exec /musl/exec_identity reply %s",expected);
        CHECK(pipe(fds) == 0);
        pid_t child = fork();
        CHECK(child >= 0);
        if (!child) {
            close(fds[0]);
            if (dup2(fds[1],STDOUT_FILENO) != STDOUT_FILENO) _exit(44);
            close(fds[1]);
            if (i % 2)
                execl("/bin/sh","sh","-c",command,(char *)0);
            else
                execl("/musl/exec_identity","exec_identity","reply",expected,(char *)0);
            _exit(45);
        }
        close(fds[1]);
        CHECK(read(fds[0],buf,sizeof buf) == (ssize_t)strlen(expected));
        CHECK(!memcmp(buf,expected,strlen(expected)));
        CHECK(read(fds[0],buf,sizeof buf) == 0);
        close(fds[0]);
        CHECK(waitpid(child,&status,0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 42);
    }
    puts("EXEC PASS 32 direct, 32 shell, reply and exit verified");
    return 0;
}
