#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <stddef.h>
#include <sys/syscall.h>
#include <unistd.h>
#include <stdint.h>
#include <string.h>
#ifndef SYS_newfstatat
#define SYS_newfstatat 79
#endif
#ifndef SYS_fstat
#define SYS_fstat 80
#endif
#define CHECK(c) do { if (!(c)) { printf("DESCRIPTOR STATUS FAIL line %d errno %d\n", __LINE__, errno); return 1; } } while (0)
int main(void) {
    _Static_assert(sizeof(struct stat)==128 && offsetof(struct stat, st_size)==48, "LP64 stat ABI");
    const char *path = "/musl/descriptor-test";
    unsigned char *page = mmap(NULL,8192,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(page != MAP_FAILED);
    CHECK(mprotect(page+4096,4096,PROT_NONE)==0);
    int fd = open(path,O_RDWR|O_CREAT|O_EXCL,0600);
    CHECK(fd >= 0 && write(fd,"delta",5)==5);
    unsigned char stat1[128] __attribute__((aligned(8)));
    memset(stat1, 0xaa, sizeof stat1);
    CHECK(syscall(SYS_fstat,fd,stat1)==0);
    for (int i=120; i<128; ++i) CHECK(stat1[i] == 0);
    uint64_t size;
    memcpy(&size,stat1+48,8);
    CHECK(size==5);
    unsigned char *buf = page+4096-129;
    memset(buf-1, '!', 130);
    CHECK(syscall(SYS_newfstatat,fd,"",buf,AT_EMPTY_PATH)==0);
    CHECK(!memcmp(buf,stat1,128) && buf[-1]=='!' && buf[128]=='!');
    CHECK(syscall(SYS_newfstatat,AT_FDCWD,path,buf+1,0)==0 && !memcmp(buf+1,stat1,128));
    CHECK(syscall(SYS_newfstatat,fd,"",buf+2,AT_EMPTY_PATH)==-1 && errno==EFAULT);
    CHECK(!memcmp(buf+1,stat1,128));
    // Use the numeric pid to force a lookup of our own descriptor table.
    char key[96], info[512];
    snprintf(key,sizeof key,"/proc/%d/fdinfo/%d",getpid(),fd);
    int meta = open(key,O_RDONLY);
    CHECK(meta >= 0);
    struct stat normal, empty;
    CHECK(syscall(SYS_fstat,meta,&normal)==0);
    CHECK(syscall(SYS_newfstatat,meta,"",&empty,AT_EMPTY_PATH)==0);
    ssize_t n = read(meta,info,sizeof info-1);
    CHECK(n>0 && normal.st_size==n && empty.st_size==n);
    info[n]=0;
    CHECK(strstr(info,"pos:\t5\n") && strstr(info,"flags:\t"));
    CHECK(close(meta)==0);
    int zero=open("/dev/zero",O_RDONLY);
    CHECK(zero>=0);
    memset(info,0x5a,sizeof info);
    CHECK(read(zero,info+1,sizeof info-2)==sizeof info-2);
    CHECK(info[0]==0x5a && info[sizeof info-1]==0x5a);
    for(size_t i=1;i+1<sizeof info;i++) CHECK(info[i]==0);
    CHECK(close(zero)==0);
    puts("ZERO STREAM PASS unaligned read and guards");
    puts("FDINFO PASS self fstat, empty path and read without fanotify");
    CHECK(!close(fd) && !unlink(path));
    CHECK(syscall(SYS_newfstatat,fd,"",buf,AT_EMPTY_PATH)==-1 && errno==EBADF);
    CHECK(!munmap(page,8192));
    puts("DESCRIPTOR STATUS PASS fstat, path, empty path, unaligned, guard page and EBADF");
    return 0;
}
