#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) {printf("TMP PUBLISH FAIL line %d errno %d\n",__LINE__,errno); return 1;} } while(0)
#define DIR "/var/tmp/staged-leaf"
#define FLAGS (O_CREAT|O_EXCL|O_RDWR|O_CLOEXEC)
static char path[64] __attribute__((aligned(64)));
static char payload[4096] __attribute__((aligned(4096)));
static unsigned char result[4096];
int main(void) {
    CHECK(!mkdir(DIR,0700));
    memset(payload,0xa7,sizeof payload);
    char *fault=mmap(NULL,4096,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(fault!=MAP_FAILED);
    const char *names[]={"7","15","x","045","abcdefg"};
    for(int i=0;i<5;i++) {
        snprintf(path,sizeof path,DIR "/%s",names[i]);
        for(int mode=0;mode<8;mode++) {
            // Leave this exact name absent, a spare file and leaf, and a
            // pre-existing free fd slot. Do no other syscall before open.
            int warm=open(path,FLAGS,0600);
            CHECK(warm>=0 && !close(warm) && !unlink(path));
            int fd=open(path,FLAGS,0600);
            CHECK(fd==warm);
            if(mode==0) {
                // Close without calling any other descriptor operation.
                CHECK(!close(fd));
                CHECK(close(fd)<0 && errno==EBADF);
                CHECK(!unlink(path));
                continue;
            }
            if(mode==1) {
                // Mutate the userspace name before a competing operation.
                char old=path[0]; path[0]='X';
                CHECK(close(fd+500)<0 && errno==EBADF);
                path[0]=old;
            }
            if(mode==2) CHECK(open(path,FLAGS,0600)<0 && errno==EEXIST);
            if(mode==3 && i==0) *(volatile char *)fault=1;
            if(mode==4) {
                for(volatile unsigned n=0;n<1000000;n++) {}
            }
            CHECK(write(fd,payload,sizeof payload)==sizeof payload);
            if(mode==5) {
                CHECK(!unlink(path));
                int next=open(path,FLAGS,0600);
                CHECK(next>=0 && next!=fd);
                struct stat a,b;
                CHECK(!fstat(fd,&a) && !fstat(next,&b));
                CHECK(a.st_nlink==0 && a.st_ino!=b.st_ino && b.st_size==0 && !close(next));
            }
            if(mode==6) {
                int shared=dup(fd);
                CHECK(shared>=0 && shared!=fd);
                CHECK(lseek(shared,0,SEEK_CUR)==sizeof payload && !close(shared));
            }
            if(mode==7) {
                int pid=fork();
                CHECK(pid>=0);
                if(!pid) _exit(lseek(fd,0,SEEK_CUR)==sizeof payload?0:1);
                int status;
                CHECK(waitpid(pid,&status,0)==pid && WIFEXITED(status) && !WEXITSTATUS(status));
            }
            int fdflags=fcntl(fd,F_GETFD); CHECK(fdflags>=0 && (fdflags&FD_CLOEXEC));
            CHECK(lseek(fd,0,SEEK_CUR)==sizeof payload);
            CHECK(pread(fd,result,sizeof result,0)==sizeof result);
            CHECK(!memcmp(result,payload,sizeof result));
            CHECK(!close(fd) && !unlink(path));
        }
    }
    CHECK(!munmap(fault,4096) && !rmdir(DIR));
    puts("TMP PUBLISH PASS immediate close, wrong fd, EEXIST, fault, delayed close, unlink, dup, fork and offsets");
    return 0;
}
