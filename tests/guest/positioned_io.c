#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) { printf("POSITION FAIL line %d errno %d\n",__LINE__,errno); return 1; } } while (0)

static unsigned char src[8193], dst[8193];

int main(void) {
    const char *path = "/musl/position.tmp";
    int fd = open(path, O_CREAT|O_EXCL|O_RDWR, 0600);
    CHECK(fd >= 0);
    int alias = dup(fd);
    CHECK(alias >= 0 && lseek(alias, 123, SEEK_SET) == 123);
    for (int i = 0; i < sizeof src; i++) src[i] = (i * 37 + (i >> 7)) & 255;
    struct iovec one = {src, sizeof src};
    CHECK(pwritev(fd, &one, 1, 0) == sizeof src);
    CHECK(lseek(fd, 0, SEEK_CUR) == 123);
    CHECK(pwrite(fd, "ABC", 3, 4095) == 3);
    memcpy(src + 4095, "ABC", 3);
    one.iov_base = dst;
    CHECK(preadv(alias, &one, 1, 0) == sizeof dst && !memcmp(src, dst, sizeof dst));
    CHECK(pread(fd, dst, 4, 8191) == 2 && !memcmp(dst, src+8191, 2));
    CHECK(lseek(alias, 0, SEEK_CUR) == 123);
    CHECK(lseek(alias, -1, SEEK_SET) == -1 && errno == EINVAL);
    struct iovec self = {&self, sizeof self};
    CHECK(preadv(fd, &self, 1, 3) == sizeof self && !memcmp(&self, src+3, sizeof self));
    unsigned char *p = mmap(0,8192,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(p != MAP_FAILED && !mprotect(p+4096,4096,PROT_NONE));
    one = (struct iovec){p+4092,8};
    CHECK(preadv(fd,&one,1,0) == -1 && errno == EFAULT);
    CHECK(pwritev(fd,&one,1,0) == -1 && errno == EFAULT);
    one.iov_len = 0;
    CHECK(preadv(fd,&one,1,0) == 0);
    struct iovec v[3] = {{dst,4095},{dst+4095,2},{dst+4097,4096}};
    for (int n = 1; n <= 3; n++) {
        memset(dst, 0, sizeof dst);
        size_t wanted = n==1 ? 4095 : n==2 ? 4097 : sizeof dst;
        CHECK(lseek(alias, 0, SEEK_SET) == 0);
        CHECK(readv(fd,v,n) == wanted && !memcmp(src,dst,wanted));
        CHECK(lseek(alias, 0, SEEK_CUR) == wanted && lseek(fd,0,SEEK_SET)==0);
        CHECK(writev(alias,v,n) == wanted);
    }
    // First destination overwrites both descriptors before the second copy.
    struct iovec overlap[2]={{overlap,sizeof overlap},{dst,5}};
    CHECK(lseek(fd,0,SEEK_SET)==0);
    CHECK(readv(fd,overlap,2)==sizeof overlap+5);
    CHECK(!memcmp(overlap,src,sizeof overlap) && !memcmp(dst,src+sizeof overlap,5));
    unsigned char unaligned[sizeof(struct iovec)*2+1] __attribute__((aligned(8)));
    struct iovec pair[2]={{p+4096,0},{dst,5}};
    memcpy(unaligned+1,pair,sizeof pair);
    CHECK(lseek(fd,0,SEEK_SET)==0);
    CHECK(syscall(SYS_readv,fd,unaligned+1,2)==5 && !memcmp(dst,src,5));
    CHECK(lseek(fd,0,SEEK_SET)==0 && syscall(SYS_writev,fd,unaligned+1,2)==5);
    pair[0]=(struct iovec){dst,3};
    pair[1]=(struct iovec){p+4095,2};
    CHECK(readv(fd,pair,2)==-1 && errno==EFAULT && lseek(fd,0,SEEK_CUR)==5);
    CHECK(writev(fd,pair,2)==-1 && errno==EFAULT && lseek(fd,0,SEEK_CUR)==5);
    CHECK(lseek(fd,sizeof src-2,SEEK_SET)==sizeof src-2);
    CHECK(readv(fd,v,2)==2 && !memcmp(dst,src+sizeof src-2,2));
    CHECK(munmap(p,8192)==0);
    puts("VECTOR PASS snapshot, unaligned, empty piece, second fault, offset and short read");
    CHECK(close(alias) == 0 && close(fd) == 0);
    fd=open(path,O_RDONLY);
    CHECK(fd>=0 && pwrite(fd,"!",1,0)==-1 && errno==EBADF);
    CHECK(pread(fd,dst,sizeof dst,0)==sizeof dst && !memcmp(dst,src,sizeof dst));
    CHECK(close(fd)==0 && !unlink(path));
    puts("POSITION PASS pread/pwrite, vector alias, guards, duplicate offset, EOF, 1/2/3 iov");
    return 0;
}
