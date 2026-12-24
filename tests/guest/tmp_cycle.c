#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <errno.h>
#include <time.h>
#define CHECK(x) do { if (!(x)) { printf("CYCLE FAIL line %d errno %d\n", __LINE__, errno); exit(1); } } while (0)
#define DIR "/var/tmp/meta-cycle"
enum { COUNT = 1200 };
static char names[COUNT][48], payload[4096], result[4096];
static long now(void) {
    struct timespec t;
    CHECK(!clock_gettime(CLOCK_MONOTONIC, &t));
    return t.tv_sec*1000000000L+t.tv_nsec;
}
int main(void) {
    alarm(30);
    CHECK(!mkdir(DIR,0700));
    for (int i=0;i<COUNT;i++) snprintf(names[i],48,DIR "/file%03d",i);
    memset(payload,0x4d,sizeof payload);
    int keep=open(DIR "/held",O_CREAT|O_RDWR,0600);
    CHECK(keep>=0 && write(keep,payload,4096)==4096);
    struct stat old, fresh;
    CHECK(!fstat(keep,&old) && !unlink(DIR "/held"));
    for (int rep=0;rep<3;rep++) {
        long start=now();
        for (int i=0;i<COUNT;i++) {
            int fd=open(names[i],O_CREAT|O_EXCL|O_RDWR,0600);
            CHECK(fd>=0 && write(fd,payload,1024)==1024 && !close(fd));
        }
        long split=now();
        for (int i=0;i<COUNT;i++) CHECK(!unlink(names[i]));
        long stop=now();
        printf("CYCLE %d x %d create/write/close %ld ns, unlink %ld ns\n",rep,COUNT,split-start,stop-split);
    }
    int fd=open(DIR "/held",O_CREAT|O_EXCL|O_RDWR,0644);
    CHECK(fd>=0 && !fstat(fd,&fresh));
    CHECK(fresh.st_ino!=old.st_ino && fresh.st_size==0 && fresh.st_nlink==1);
    CHECK(!fstat(keep,&old) && old.st_nlink==0);
    CHECK(pread(keep,result,4096,0)==4096 && !memcmp(payload,result,4096));
    CHECK(pwrite(fd,"Z",1,0)==1);
    CHECK(pwrite(fd,"X",1,4095)==1 && pread(fd,result,4096,0)==4096);
    CHECK(result[0]=='Z');
    for (int i=1;i<4095;i++) CHECK(!result[i]);
    CHECK(result[4095]=='X');
    unsigned char *p=mmap(NULL,4096,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
    CHECK(p!=MAP_FAILED && p[4095]=='X');
    CHECK(!close(fd) && !unlink(DIR "/held"));
    for (int i=0;i<100;i++) {
        int k=open(DIR "/held",O_CREAT|O_EXCL|O_RDWR,0600);
        CHECK(k>=0 && !fstat(k,&fresh) && fresh.st_size==0 && fresh.st_ino!=old.st_ino);
        CHECK(write(k,payload,1)==1 && !close(k) && !unlink(DIR "/held"));
    }
    CHECK(p[4095]=='X' && p[0]=='Z' && !munmap(p,4096));
    for (int expand=0;expand<2;expand++) {
        fd=open(DIR "/short",O_CREAT|O_EXCL|O_RDWR,0600);
        CHECK(fd>=0 && write(fd,payload,13)==13);
        if (expand) CHECK(!ftruncate(fd,4096));
        CHECK(pread(fd,result,4096,0)==(expand ? 4096 : 13));
        if (expand) for (int i=13;i<4096;i++) CHECK(!result[i]);
        p=mmap(NULL,4096,PROT_READ,MAP_SHARED,fd,0);
        CHECK(p!=MAP_FAILED && !memcmp(p,payload,13));
        for (int i=13;i<4096;i++) CHECK(!p[i]);
        CHECK(!munmap(p,4096) && !close(fd) && !unlink(DIR "/short"));
    }
    CHECK(!close(keep) && !rmdir(DIR));
    puts("CYCLE PASS 3600 lifetimes, open and mapped unlink, fresh identity and sparse zero fill");
}
