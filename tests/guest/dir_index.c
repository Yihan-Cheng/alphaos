#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <string.h>
#include <unistd.h>
#define CHECK(expr) do { if (!(expr)) {printf("INDEX FAIL line %d errno %d\n",__LINE__,errno);return 1;} } while (0)
#define BASE "/var/tmp/index"
static char paths[320][40];
static const char *extras[] = {"00","01","000","001","+1","-1","1a","9x","99999","f"};
int main(void) {
    CHECK(!mkdir(BASE,0700));
    for (int i=0;i<320;i++) {
        snprintf(paths[i],40,BASE "/%d",i);
        int fd=open(paths[i],O_CREAT|O_EXCL|O_RDWR,0600);
        CHECK(fd>=0 && write(fd,&i,sizeof i)==sizeof i && !close(fd));
    }
    char s[40];
    for (int i=0;i<10;i++) {
        snprintf(s,40,BASE "/%s",extras[i]);
        int fd=open(s,O_CREAT|O_EXCL|O_RDWR,0600);
        CHECK(fd>=0 && write(fd,&i,sizeof i)==sizeof i && !close(fd));
    }
    for (int i=319;i>=0;i--) {
        int value=-1,fd=open(paths[i],O_RDONLY);
        CHECK(fd>=0 && read(fd,&value,sizeof value)==sizeof value && i==value && !close(fd));
        CHECK(open(paths[i],O_CREAT|O_EXCL|O_RDWR,0600)<0 && errno==EEXIST);
    }
    DIR *dir=opendir("/var/tmp/index");
    CHECK(dir);
    int seen=0;
    struct dirent *e;
    while ((e=readdir(dir))) if (strcmp(e->d_name,".") && strcmp(e->d_name,"..")) seen++;
    CHECK(!closedir(dir) && seen==330);
    int old=open(paths[13],O_RDONLY),v=-1;
    CHECK(old>=0 && !rename(paths[13],BASE "/plain") && !rename(BASE "/plain",paths[13]));
    CHECK(!link(paths[13],BASE "/extra") && !unlink(paths[13]));
    struct stat st;
    CHECK(!fstat(old,&st) && st.st_nlink==1 && !unlink(BASE "/extra"));
    CHECK(!fstat(old,&st) && st.st_nlink==0 && read(old,&v,sizeof v)==sizeof v && v==13 && !close(old));
    CHECK(rmdir(BASE)<0 && errno==ENOTEMPTY);
    for (int i=0;i<320;i++) if (i!=13) CHECK(!unlink(paths[i]));
    for (int i=0;i<10;i++) {
        snprintf(s,40,BASE "/%s",extras[i]);
        int fd=open(s,O_RDONLY);
        CHECK(fd>=0 && read(fd,&v,sizeof v)==sizeof v && v==i && !close(fd) && !unlink(s));
    }
    CHECK(!rmdir(BASE));
    puts("INDEX PASS 330 mixed keys, readdir, exclusive create, rename, hard links and held descriptor");
    return 0;
}
