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
    // Alternate two populated siblings, including a change of prefix
    // length across a word boundary and a third, nonexistent directory.
    static char siblings[2][96][64] __attribute__((aligned(4096)));
    const char *parents[] = {BASE "/a", BASE "/longdir"};
    for (int d=0;d<2;d++) {
        CHECK(!mkdir(parents[d],0700));
        for (int i=95;i>=0;i--) {
            snprintf(siblings[d][i],64,"%s/%d",parents[d],i);
            int f=open(siblings[d][i],O_WRONLY|O_CREAT|O_EXCL,0600), tag=d*100+i;
            CHECK(f>=0 && write(f,&tag,sizeof tag)==sizeof tag && !close(f));
        }
    }
    for(int i=0;i<96;i++) CHECK(!unlink(siblings[i&1][i]));
    CHECK(unlink(BASE "/missing/3")<0 && errno==ENOENT);
    for(int i=0;i<96;i++){
        int d=1-(i&1),tag=-1;
        int f=open(siblings[d][i],O_RDONLY);
        CHECK(f>=0 && read(f,&tag,sizeof tag)==sizeof tag && tag==d*100+i && !close(f));
    }
    for (int i=95;i>=0;i--) CHECK(!unlink(siblings[1-(i&1)][i]));
    CHECK(!rmdir(parents[0]) && !rmdir(parents[1]));
    puts("SIBLING PASS alternating 192 entries, name lengths, misses and retained data");
    CHECK(!rmdir(BASE));
    puts("INDEX PASS 330 mixed keys, readdir, exclusive create, rename, hard links and held descriptor");
    return 0;
}
