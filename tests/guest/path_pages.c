#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <fcntl.h>
#include <unistd.h>
#include <stdio.h>
#include <string.h>
#include <errno.h>
#define CHECK(x) do { if (!(x)) {printf("PATH FAIL %d errno=%d\n",__LINE__,errno);return 1;} } while (0)
int main(void) {
    const char dir[]="/var/tmp/snap";
    char *buf=mmap(NULL,8192,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(buf!=MAP_FAILED && !mkdir(dir,0700));
    for (int i=0;i<8;i++) {
        for (int n=18;n<=72;n++) {
            char *s=buf+i;
            memset(s,'a',n);
            memcpy(s,dir,sizeof dir-1);
            s[sizeof dir-1]='/';
            s[n]=0;
            int fd=open(s,O_CREAT|O_RDWR|O_EXCL,0600);
            CHECK(fd>=0 && !close(fd));
            char *other=buf+4096-n+1;
            memcpy(other,s,n+1);
            CHECK(!unlink(other));
        }
    }
    char *end=buf+4096;
    const char name[]="/var/tmp/snap/\xe6\xb5\x8b";
    memcpy(end-sizeof name,name,sizeof name);
    CHECK(!mprotect(end,4096,PROT_NONE));
    int fd=open(end-sizeof name,O_CREAT|O_EXCL|O_RDWR,0600);
    CHECK(fd>=0 && !close(fd));
    end[-1]='z';
    CHECK(unlink(end-sizeof name)<0 && errno==EFAULT);
    end[-1]=0;
    CHECK(unlink((void*)((unsigned long)(end-sizeof name)|(1UL<<62)))<0 && errno==EFAULT);
    CHECK(!unlink(end-sizeof name));
    CHECK(!munmap(buf,8192) && !rmdir(dir));
    puts("PATH PASS 440 alignments and lengths, UTF-8, page boundary and invalid addresses");
    return 0;
}
