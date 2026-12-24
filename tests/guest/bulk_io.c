#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { printf("BULK FAIL line %d errno %d\n", __LINE__, errno); return 1; } } while (0)
enum { len = 145 * 4096 + 113, nfiles = 137 };
static unsigned char src[len+64], dst[len+64];

static volatile sig_atomic_t sequence;
static void nested(int sig, siginfo_t *info, void *context)
{
    if (!context || !info || info->si_signo != sig) return;
    if (sig == SIGUSR1 && sequence == 0) {
        sequence = 1;
        if (!kill(getpid(), SIGUSR2) && sequence == 2) sequence = 3;
    } else if (sig == SIGUSR2 && sequence == 1) {
        sequence = 2;
    }
}

int main(void)
{
    unsigned long original, current, input = 1UL << (SIGUSR1-1);
    CHECK(!syscall(SYS_rt_sigprocmask, SIG_SETMASK, NULL, &original, sizeof original));
    CHECK(!syscall(SYS_rt_sigprocmask, SIG_SETMASK, &input, &input, sizeof input));
    CHECK(input == original);
    CHECK(!syscall(SYS_rt_sigprocmask, SIG_SETMASK, &original, &current, sizeof current));
    CHECK(current == (1UL << (SIGUSR1-1)));
    puts("BULK PASS aliased signal masks");
    struct sigaction sa = {.sa_sigaction = nested, .sa_flags = SA_SIGINFO};
    sigemptyset(&sa.sa_mask);
    CHECK(!sigaction(SIGUSR1, &sa, NULL) && !sigaction(SIGUSR2, &sa, NULL));
    CHECK(!kill(getpid(), SIGUSR1) && sequence == 3);
    puts("BULK PASS nested signal frames");
    int fds[nfiles], high = 0;
    char path[120];
    fd_set set;
    FD_ZERO(&set);
    CHECK(!mkdir("/var/tmp/alpha-io", 0700));
    for (int i = 0; i < nfiles; i++) {
        snprintf(path, sizeof path, "/var/tmp/alpha-io/%d", i);
        int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
        CHECK(fd >= 0 && fd < FD_SETSIZE);
        fds[i] = fd;
        if (fd > high) high = fd;
        FD_SET(fd, &set);
    }
    struct timeval zero = {0};
    CHECK(select(high+1, NULL, &set, NULL, &zero) == nfiles);
    for (int i = 0; i < nfiles; i++) CHECK(FD_ISSET(fds[i], &set));
    CHECK(!close(high));
    CHECK(select(high+1, NULL, &set, NULL, &zero) == -1 && errno == EBADF);
    puts("BULK PASS multiword select");
    unsigned seed = 0xabc123u;
    for (size_t i = 0; i < sizeof src; i++) {
        seed = seed * 1664525u + 1013904223u;
        src[i] = seed >> 24;
    }
    const char *short_name = "/var/tmp/alpha-io/测试1";
    const char *long_name = "/var/tmp/alpha-io/测试12";
    int keep = open(short_name, O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(keep >= 0 && write(keep, "old", 3) == 3);
    CHECK(!rename(short_name,long_name));
    CHECK(!rename(long_name,short_name));
    CHECK(!unlink(short_name));
    int fresh_fd = open(short_name, O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(fresh_fd >= 0 && write(fresh_fd, "new", 3) == 3);
    CHECK(pread(keep,dst,3,0) == 3 && !memcmp(dst,"old",3));
    CHECK(pread(fresh_fd,dst,3,0) == 3 && !memcmp(dst,"new",3));
    struct stat old_attr, new_attr;
    CHECK(!fstatat(keep,"",&old_attr,AT_EMPTY_PATH) && old_attr.st_nlink == 0);
    CHECK(!fstatat(fresh_fd,"",&new_attr,AT_EMPTY_PATH) && new_attr.st_nlink == 1);
    CHECK(old_attr.st_ino != new_attr.st_ino);
    CHECK(!close(keep) && !close(fresh_fd) && !unlink(short_name));
    puts("BULK PASS inline/shared UTF-8 rename and recreate");
    int fd = fds[1];
    static const char lookup[] = "/var/tmp/alpha-io/1";
    for (int i = 64; i <= 65; ++i)
        memcpy(src + 3 + i * 4096, lookup, sizeof lookup);
    CHECK(fd != high && write(fd, src+3, len) == len);
    memset(dst, 0x9a, sizeof dst);
    CHECK(pread(fd, dst+13, len, 0) == len);
    CHECK(!memcmp(src+3, dst+13, len) && dst[12] == 0x9a && dst[len+13] == 0x9a);
    unsigned char *view = mmap(NULL, len, PROT_READ|PROT_WRITE, MAP_PRIVATE, fd, 0);
    CHECK(view != MAP_FAILED);
    // Cache an odd translation with its even sibling absent. Install
    // that sibling at the far end of a separate 64-page fault window,
    // then use it from the kernel without a prior user-space read.
    size_t even = 64 + (((unsigned long)view >> 12) & 1);
    volatile unsigned char *touch = view;
    CHECK(touch[(even+1)*4096] == src[3+(even+1)*4096]);
    CHECK(touch[(even-63)*4096] == src[3+(even-63)*4096]);
    struct stat mapped, opened;
    CHECK(!stat((const char *)view + even*4096, &mapped) && !fstat(fd, &opened));
    CHECK(mapped.st_ino == opened.st_ino && mapped.st_size == len);
    puts("BULK PASS adjacent translation and syscall pathname");
    view[100*4096] = 77;
    CHECK(!memcmp(view, src+3, 100*4096));
    CHECK(!memcmp(view+100*4096+1, src+3+100*4096+1, len-100*4096-1));
    CHECK(view[100*4096] == 77);
    CHECK(pread(fd,dst,len,0) == len && !memcmp(src+3,dst,len));
    CHECK(!munmap(view, len));
    static const unsigned sizes[] = {511,512,513,1023,1024,1536,2047,2048,2049,2560,3584,4095,4096,4097,8193};
    for (size_t i=0; i<sizeof sizes/sizeof sizes[0]; ++i) {
        unsigned n = sizes[i];
        for (unsigned j=0; j<8; ++j) {
            unsigned char *p = dst + 8 + j;
            memset(p-1, 0xab, n+2);
            CHECK(pread(fd, p, n, 0) == n);
            CHECK(!memcmp(src+3,p,n) && p[-1] == 0xab && p[n] == 0xab);
        }
    }
    for (int start=0; start<8; ++start) {
        for (int dest=0; dest<8; ++dest) {
            for (int n=127; n<=144; ++n) {
                unsigned char *p = dst + 8 + dest;
                memset(p-1,0xaa,n+2);
                CHECK(pread(fd,p,n,start) == n);
                CHECK(!memcmp(p,src+3+start,n) && p[-1] == 0xaa && p[n] == 0xaa);
            }
        }
    }
    puts("BULK PASS 120 bulk and 1152 threshold copy cases");
    puts("BULK PASS unaligned bytes, resident mmap and private COW");
    for (int i = 0; i < nfiles; i++) {
        snprintf(path, sizeof path, "/var/tmp/alpha-io/%d", i);
        CHECK(!unlink(path));
        if (fds[i] != high) {
            struct stat st;
            CHECK(!fstat(fds[i], &st) && st.st_nlink == 0);
            CHECK(!close(fds[i]));
        }
    }
    // Offsets cover all word alignments and a pathname crossing a page.
    _Alignas(4096) static char names[8192];
    for (int i = 0; i < 10; i++) {
        char *name = names + (i < 8 ? i : 4095);
        snprintf(name, 120, "/var/tmp/alpha-io/测试-%0*d", i == 9 ? 66 : 2, i);
        int fresh = open(name, O_CREAT | O_EXCL | O_WRONLY, 0600);
        CHECK(fresh >= 0 && !close(fresh) && !unlink(name));
    }
    CHECK(!rmdir("/var/tmp/alpha-io"));
    puts("BULK PASS unlink and held handles");
    return 0;
}
