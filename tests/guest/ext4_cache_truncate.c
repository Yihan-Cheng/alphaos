#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/reboot.h>
#include <unistd.h>

static int checks, failures;

static int check(int ok, const char *name) {
    printf("CHECK %s %s\n", ok ? "PASS" : "FAIL", name);
    checks++;
    failures += !ok;
    return ok;
}

static int match(int fd, off_t offset, const void *expected, size_t n) {
    unsigned char buf[1024];
    if (n > sizeof(buf)) return 0;
    const ssize_t got = pread(fd, buf, n, offset);
    if (got != (ssize_t)n) {
        printf("READ offset=%lld wanted=%zu got=%zd errno=%d\n", (long long)offset, n, got, errno);
        return 0;
    }
    return memcmp(buf, expected, n) == 0;
}

static int eof(int fd, off_t offset) {
    char byte;
    return pread(fd, &byte, 1, offset) == 0;
}

static void durability(void) {
    int fd = open("/durable", O_RDWR|O_CREAT|O_TRUNC, 0600);
    if (!check(fd >= 0, "persist-open")) return;
    check(write(fd, "saved", 5) == 5, "persist-write");
    int rc = fsync(fd);
    printf("FSYNC durable rc=%d errno=%d\n", rc, rc < 0 ? errno : 0);
    check(rc == 0, "persist-fsync");
    check(close(fd) == 0, "persist-close");
    fd = open("/durable", O_RDONLY);
    check(fd >= 0 && match(fd,0,"saved",5) && eof(fd,5), "persist-reopen");
    if (fd >= 0) close(fd);
}

static void shared(void) {
    int a = open("/data", O_RDWR|O_CREAT|O_TRUNC,0600);
    int b = open("/data", O_RDWR);
    if (!check(a >= 0 && b >= 0,"shared-open")) return;
    check(write(a,"first",5) == 5, "write-first");
    check(match(a,0,"first",5), "same-fd-read-after-write");
    check(match(b,0,"first",5), "second-fd-read-after-write");
    int ap = open("/data",O_WRONLY|O_APPEND);
    if (check(ap >= 0,"append-open")) {
        check(write(ap,"+x",2)==2, "append-write");
        check(match(a,0,"first+x",7) && eof(b,7), "append-visible");
        close(ap);
    }
    check(ftruncate(a,2)==0,"truncate-shrink");
    check(match(b,0,"fi",2) && eof(b,2), "truncate-eof-other-fd");
    check(ftruncate(a,8)==0, "truncate-extend");
    const unsigned char expected[8]={'f','i'};
    check(match(b,0,expected,8) && eof(b,8), "extended-range-zero-and-eof");
    check(fsync(a)==0, "extend-fsync");
    int reopened = open("/data", O_RDONLY);
    check(reopened>=0 && match(reopened,0,expected,8) && eof(reopened,8), "extend-reopen-size-and-zero");
    if (reopened>=0) close(reopened);
    check(ftruncate(a,8192)==0, "extend-across-pages");
    const unsigned char zeros[1024]={0};
    check(match(b,4096,zeros,sizeof(zeros)) && eof(b,8192), "extended-page-zero-and-eof");
    check(pwrite(a,"secret",6,4093)==6, "cross-page-tail-write");
    check(ftruncate(a,4095)==0 && ftruncate(a,4100)==0, "cross-page-shrink-extend");
    const unsigned char tail[7]={'s','e'};
    check(match(b,4093,tail,7) && eof(b,4100), "cross-page-discarded-tail-zero");
    check(pwrite(a,"X",1,8192)==1, "sparse-write");
    const unsigned char zero[1024]={0};
    check(match(b,4096,zero,sizeof(zero)), "hole-page-zero");
    check(match(b,8192,"X",1) && eof(b,8193), "sparse-tail");
    check(fsync(a)==0, "sparse-fsync");
    close(b);
    close(a);
}

static void cold(void) {
    int fd = open("/seed",O_RDWR);
    if (!check(fd >= 0,"cold-open")) return;
    check(match(fd,4094,"DEFGH",5), "cold-read-across-page");
    check(pwrite(fd,"zy",2,4095)==2, "write-across-page");
    check(match(fd,4094,"DzyGH",5), "page-boundary-neighbors-preserved");
    check(ftruncate(fd,4096)==0 && ftruncate(fd,8192)==0, "cold-page-aligned-shrink-extend");
    const unsigned char zeros[1024]={0};
    check(match(fd,4096,zeros,sizeof(zeros)) && eof(fd,8192), "cold-page-aligned-zero");
    check(fsync(fd)==0, "cold-fsync");
    close(fd);
}

static void namespace_probe(void) {
    int fd=open("/name-old", O_CREAT|O_RDWR,0600);
    if (!check(fd>=0,"namespace-open")) return;
    check(write(fd,"old",3)==3,"namespace-write");
    if (!check(rename("/name-old","/name-new")==0,"rename")) return;
    check(match(fd,0,"old",3),"rename-open-fd-data");
    int second=open("/name-new",O_RDWR);
    if (!check(second>=0,"rename-open-new-name")) return;
    check(match(second,0,"old",3),"rename-second-fd-data");
    if (!check(unlink("/name-new")==0,"unlink")) return;
    check(match(second,0,"old",3), "unlink-open-fd-data");
    check(pwrite(fd,"a",1,1)==1 && match(second,0,"oad",3),"unlink-open-fd-write");
    if (close(second)<0 || close(fd)<0) check(0,"namespace-close");
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int mode=open("/namespace-mode",O_RDONLY);
    if (mode>=0) {
        close(mode);
        namespace_probe();
    } else {
        durability();
        shared();
        cold();
    }
    printf("PROBE_END checks=%d failed=%d\n",checks,failures);
    if (getpid()==1) reboot(RB_POWER_OFF);
    return failures != 0;
}
