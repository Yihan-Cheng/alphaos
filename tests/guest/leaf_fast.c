#define _GNU_SOURCE
#include <sys/stat.h>
#include <sys/mman.h>
#include <fcntl.h>
#include <unistd.h>
#include <stdio.h>
#include <errno.h>
#include <string.h>
#define CHECK(x) do { if (!(x)) {printf("LEAF FAST FAIL line %d errno=%d\n",__LINE__,errno);return 1;} } while (0)

int main(void) {
    static const char *keys[]={"0","9","15","157","015","09","f","x2","a.b","xy01","a1234","123456","abcdefg","abcdefgh","\xc3\xa9"};
    char dir[72]="/var/tmp/";
    char *mem=mmap(NULL,8192,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(mem!=MAP_FAILED && !mprotect(mem+4096,4096,PROT_NONE));
    char *path=mem+4096-64;
    alarm(15);
    for(int n=10;n<=55;n++) {
        memset(dir+9,'k',n-9);
        dir[n]=0;
        CHECK(!mkdir(dir,0700));
        const int count=sizeof(keys)/sizeof(keys[0]);
        for(int i=0;i<count;i++) {
            if (n+1+strlen(keys[i])>=64) continue;
            memset(path,0xff,64);
            snprintf(path,64,"%s/%s",dir,keys[i]);
            int fd=open(path,O_RDWR|O_CREAT|O_EXCL,0600);
            CHECK(fd>=0 && write(fd,&i,sizeof i)==sizeof i && !close(fd));
        }
        for(int i=count-1;i>=0;i--) {
            if (n+1+strlen(keys[i])>=64) continue;
            memset(path,'/',64);
            snprintf(path,64,"%s/%s",dir,keys[i]);
            int fd=open(path,O_RDONLY), value=-1;
            CHECK(fd>=0 && read(fd,&value,sizeof value)==sizeof value && value==i && !close(fd));
            CHECK(!unlink(path));
            CHECK(unlink(path)<0 && errno==ENOENT);
        }
        CHECK(!rmdir(dir));
    }
    CHECK(!munmap(mem,8192));
    puts("LEAF FAST PASS 46 parent lengths, guard page, exact keys, suffix isolation and removal");
    return 0;
}
