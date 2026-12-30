// Dirty old frames, append short chunks into fresh pages, then expose
// every unwritten suffix through truncation and a shared mapping.
#define _GNU_SOURCE
#include <fcntl.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) { dprintf(1,"TAIL FAIL line=%d errno=%d\n",__LINE__,errno); return 1; } } while (0)
enum { P = 4096, N = 65 };
static unsigned char data[P] __attribute__((aligned(P)));
static unsigned char got[P] __attribute__((aligned(P)));

static int check_file(const char *path) {
    int fd = open(path,O_CREAT|O_EXCL|O_RDWR,0600);
    CHECK(fd >= 0);
    memset(data,0xd5,P);
    for (int i=0;i<N;++i) CHECK(write(fd,data,P)==P);
    CHECK(!ftruncate(fd,0));
    CHECK(!lseek(fd,0,SEEK_SET));
    for (int i=0;i<N;++i) {
        int n = (i==N-1) ? 197 : P;
        memset(data,i+1,P);
        for (int j=0;j<n;j+=1024) {
            int take = n-j<1024 ? n-j : 1024;
            CHECK(write(fd,data,take)==take);
        }
    }
    memset(got,0xa5,P);
    CHECK(pread(fd,got,P,(N-1)*P)==197 && got[197]==0xa5);
    CHECK(!ftruncate(fd,N*P));
    unsigned char *m = mmap(NULL,N*P,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
    CHECK(m!=MAP_FAILED);
    for (int i=0;i<N;++i) {
        CHECK(pread(fd,got,P,i*P)==P);
        for (int j=0;j<P;++j) {
            unsigned char expected = i==N-1 && j>=197 ? 0 : i+1;
            CHECK(got[j]==expected && m[i*P+j]==expected);
        }
    }
    CHECK(!munmap(m,N*P));
    CHECK(!close(fd) && !unlink(path));
    return 0;
}
int main(void) {
    CHECK(!check_file("/musl/tailcheck"));
    CHECK(!check_file("/var/tmp/tailcheck"));
    puts("TAIL PASS overwrite, EOF short read, truncate growth, shared suffix zeroes");
    return 0;
}
