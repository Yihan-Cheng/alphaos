#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) {printf("REUSE FAIL line %d errno %d\n",__LINE__,errno);exit(1);} } while (0)
#define ROOT "/var/tmp/reuse"
static _Alignas(8) char a[80]=ROOT "/f", b[80]=ROOT "/7";
int main(void) {
    alarm(10);
    CHECK(!mkdir(ROOT,0700) && !mount("tmpfs",ROOT,"tmpfs",0,NULL));
    int first=open(a,O_CREAT|O_RDWR|O_EXCL,0600);
    CHECK(first>=0 && write(first,"old",3)==3);
    int high=fcntl(first,F_DUPFD,70), low=dup(first);
    CHECK(high>=70 && low==first+1);
    CHECK(!unlink(a) && !close(first));
    int fresh=open(b,O_CREAT|O_RDONLY|O_EXCL,0640);
    struct stat p,q;
    char buf[4]={};
    CHECK(fresh==first && read(fresh,buf,1)==0);
    CHECK(write(fresh,buf,1)==-1 && errno==EBADF);
    CHECK(!fstat(fresh,&p) && !fstat(low,&q) && p.st_ino!=q.st_ino && q.st_nlink==0);
    CHECK(!close(low) && pread(high,buf,3,0)==3 && !memcmp(buf,"old",3));
    int other=dup(high);
    CHECK(other==low && !close(high) && !close(other) && !close(fresh));
    CHECK(!mount(NULL,ROOT,NULL,MS_REMOUNT|MS_RDONLY,NULL));
    CHECK(unlink(b)==-1 && errno==EROFS);
    CHECK(!mount(NULL,ROOT,NULL,MS_REMOUNT,NULL) && !unlink(b));
    CHECK(!umount(ROOT) && !rmdir(ROOT));
    int fds[2];
    CHECK(!pipe(fds));
    enum { P=4096 };
    char *m=mmap(NULL,9*P,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(m!=MAP_FAILED);
    for(int i=0;i<9;i++) {
        m[i*P]=i+1;
        CHECK(write(fds[1],m+i*P,1)==1 && read(fds[0],m+i*P+1,1)==1);
    }
    CHECK(!madvise(m+5*P,P,MADV_DONTNEED));
    CHECK(!mprotect(m+3*P,2*P,PROT_READ));
    CHECK(write(fds[1],"z",1)==1 && read(fds[0],m+4*P,1)==-1 && errno==EFAULT);
    CHECK(!mprotect(m+3*P,2*P,PROT_READ|PROT_WRITE));
    CHECK(read(fds[0],m+4*P,1)==1 && m[4*P]=='z' && m[5*P]==0);
    CHECK(!munmap(m+2*P,P));
    CHECK(write(fds[1],m+2*P,1)==-1 && errno==EFAULT);
    CHECK(m[P]==2 && m[3*P+1]==4 && m[8*P]==9);
    CHECK(!munmap(m,2*P) && !munmap(m+3*P,6*P));
    CHECK(!close(fds[0]) && !close(fds[1]));
    puts("REUSE PASS lowest free fd, held unlink, RO remount, VMA split and stale buffer rejection");
    return 0;
}
