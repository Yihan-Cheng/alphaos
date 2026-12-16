#define _GNU_SOURCE
#include <fcntl.h>
#include <sys/syscall.h>
#include <stdint.h>
#include <sys/uio.h>
#include <unistd.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#define CHECK(x) do { if (!(x)) {printf("FAIL line=%d errno=%d %s\n",__LINE__,errno,#x);return 1;} }while (0)
static char src[65536], dst[65536];
static long micros(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec*1000000L+t.tv_nsec/1000;
}
// fanotify metadata for an access or modification mark without FID records.
struct event {
    uint32_t size;
    uint8_t version, reserved;
    uint16_t metadata_size;
    uint64_t mask;
    int32_t fd, pid;
};

static int notify(int fd) {
    const unsigned nonblock = 2, add = 1, access = 1, modify = 2;
    int group = syscall(SYS_fanotify_init, nonblock, O_RDONLY);
    CHECK(group >= 0);
    CHECK(syscall(SYS_fanotify_mark, group, add, access | modify, AT_FDCWD, "/probe-data") == 0);
    struct event ev;
    CHECK(lseek(fd, 0, SEEK_SET) == 0);
    CHECK(write(fd, "Q", 1) == 1);
    CHECK(read(group, &ev, sizeof ev) == sizeof ev && ev.mask == modify && ev.fd >= 0);
    close(ev.fd);
    CHECK(lseek(fd, 0, SEEK_SET) == 0);
    char ch = 0;
    CHECK(read(fd, &ch, 1) == 1 && ch == 'Q');
    CHECK(read(group, &ev, sizeof ev) == sizeof ev && ev.mask == access && ev.fd >= 0);
    close(ev.fd);
    CHECK(read(group, &ev, sizeof ev) < 0 && errno == EAGAIN);
    close(group);
    CHECK(write(fd, "R", 1) == 1);
    return 0;
}

static int directory_splice(void) {
    int fds[2];
    CHECK(pipe2(fds, O_NONBLOCK) == 0);
    int dir = open("/", O_RDONLY | O_DIRECTORY);
    CHECK(dir >= 0);
    errno = 0;
    CHECK(syscall(SYS_splice, dir, NULL, fds[1], NULL, 1, 0) == -1 && errno == EINVAL);
    CHECK(write(fds[1], "x", 1) == 1);
    char buf[2];
    CHECK(read(fds[0], buf, sizeof(buf)) == 1 && buf[0] == 'x');
    CHECK(close(dir) == 0 && close(fds[0]) == 0 && close(fds[1]) == 0);
    puts("DIRECTORY SPLICE PASS");
    return 0;
}

int main(void){
    CHECK(directory_splice() == 0);
    setbuf(stdout, NULL);
    alarm(30);
    for(int i=0;i<65536;i++) src[i]=(char)(31*i+7);
    int f=open("/probe-data", O_CREAT|O_RDWR|O_TRUNC,0644);
    CHECK(f>=0);
    CHECK(write(f,src,16384)==16384);
    CHECK(lseek(f,37,SEEK_SET)==37);
    struct iovec v[]={{src+5,2049},{NULL,0},{src+3013,4101}};
    CHECK(pwritev(f,v,3,4090)==6150);
    CHECK(lseek(f,0,SEEK_CUR)==37);
    struct iovec out[]={{dst,4096},{dst+4096,2054}};
    CHECK(preadv(f,out,2,4090)==6150);
    CHECK(!memcmp(src+5,dst,2049) && !memcmp(src+3013,dst+2049,4101));
    CHECK(pread(f,dst,128,16379)==5);
    CHECK(lseek(f,0,SEEK_CUR)==37);
    CHECK(read(f,dst,32)==32 && !memcmp(dst,src+37,32));
    CHECK(pwrite(f,src,1024,16384)==1024);
    CHECK(lseek(f,0,SEEK_CUR)==69);
    CHECK(writev(f,v,3)==6150 && lseek(f,0,SEEK_CUR)==6219);
    CHECK(lseek(f,69,SEEK_SET)==69 && readv(f,out,2)==6150);
    CHECK(!memcmp(src+5,dst,2049) && !memcmp(src+3013,dst+2049,4101));
    CHECK(write(f,src,0)==0);
    int a=open("/probe-data",O_WRONLY|O_APPEND);
    CHECK(a>=0 && write(a,src+2,7)==7);
    CHECK(pread(f,dst,12,17408)==7 && !memcmp(dst,src+2,7));
    CHECK(read(a,dst,1)<0 && errno==EBADF);
    close(a);
    CHECK(pwrite(f,src,65536,0)==65536);
    long start=micros();
    for(int i=0;i<4096;i++){
        int off=(i*37%64)*1024;
        CHECK(lseek(f,off,SEEK_SET)==off && read(f,dst,1024)==1024 && !memcmp(dst,src+off,1024));
    }
    printf("file PASS random-4096-us %ld\n",micros()-start);
    CHECK(!notify(f));
    CHECK(!notify(f));
    puts("NOTIFY PASS");
    CHECK(unlink("/probe-data") == 0);
    int other = open("/probe-data", O_CREAT|O_RDWR|O_TRUNC, 0644);
    CHECK(other >= 0 && write(other, "X", 1) == 1);
    CHECK(pread(f,dst,2,0) == 2 && !memcmp(dst,"QR",2));
    CHECK(pread(other,dst,2,0) == 1 && dst[0] == 'X');
    CHECK(pwrite(f,"OLD",3,0) == 3);
    CHECK(pread(f,dst,3,0) == 3 && !memcmp(dst,"OLD",3));
    close(f);
    // A stale writeback would have extended the replacement file.
    CHECK(pread(other,dst,1,4096) == 0);
    CHECK(pread(other,dst,3,0) == 1 && dst[0] == 'X');
    int replacement = open("/probe-new", O_CREAT|O_RDWR|O_TRUNC, 0644);
    CHECK(replacement >= 0 && write(replacement,"NEW",3) == 3);
    CHECK(rename("/probe-new", "/probe-data") == 0);
    CHECK(pread(other,dst,1,0) == 1 && dst[0] == 'X');
    CHECK(pwrite(other,"OLD",3,0) == 3);
    close(other);
    CHECK(pread(replacement,dst,3,0) == 3 && !memcmp(dst,"NEW",3));
    close(replacement);
    int reopened = open("/probe-data", O_RDONLY);
    CHECK(reopened >= 0 && pread(reopened,dst,3,0) == 3 && !memcmp(dst,"NEW",3));
    close(reopened);
    unlink("/probe-data");
    puts("FILE_IO PASS");
    return 0;
}
