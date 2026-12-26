#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { dprintf(1,"PAIR APPEND FAIL line %d errno %d\n",__LINE__,errno); return 1; } } while (0)
enum { P=4096, CAP=128*P };
static unsigned char expected[CAP], bytes[CAP], input[2*P] __attribute__((aligned(P)));
// Transition out of the private prefix on the fourth 1024+1 append.
// The vector stays in place while source bytes and then addresses change.
static int split_append(const char *path) {
    int fd=open(path,O_RDWR|O_CREAT|O_EXCL,0600);
    CHECK(fd>=0 && !unlink(path));
    int copy=dup(fd);
    CHECK(copy>=0);
    struct stat st;
    unsigned char suffix=0;
    struct iovec pair[]={{input,1024},{&suffix,1}};
    size_t used=0;
    for(int i=0;i<72;i++){
        input[0]=i;
        suffix=23+i;
        if(i==27) pair[0].iov_base=input+7;
        if(i==34) pair[0].iov_len=1019;
        CHECK(writev(i<52?fd:copy,pair,2)==(ssize_t)(pair[0].iov_len+1));
        memcpy(expected+used,pair[0].iov_base,pair[0].iov_len);
        used+=pair[0].iov_len;
        expected[used++]=suffix;
        if(i==3 || i==8 || i==40){
            CHECK(!fstat(fd,&st) && st.st_size==(off_t)used);
            CHECK(st.st_blocks==(blkcnt_t)((used+P-1)/P*8));
        }
    }
    pair[1].iov_base=(void*)-1;
    CHECK(writev(copy,pair,2)==-1 && errno==EFAULT);
    CHECK(lseek(fd,0,SEEK_CUR)==(off_t)used);
    CHECK(pread(fd,bytes,used,0)==(ssize_t)used && !memcmp(bytes,expected,used));
    CHECK(!close(copy) && !close(fd));
    puts("PAIR SPLIT PASS first spill, fstat, repeated addresses, resized iovec, EFAULT fallback");
    return 0;
}

int main(int argc, char **argv){
    const char *path=argc>1?argv[1]:"/var/tmp/pair-append";
    CHECK(!split_append(path));
    int fd=open(path,O_RDWR|O_CREAT|O_EXCL,0600);
    CHECK(fd>=0);
    int copy=dup(fd), ro=open(path,O_RDONLY);
    CHECK(copy>=0 && ro>=0 && !unlink(path));
    for(int i=0;i<2*P;i++) input[i]=(i*93+i/29)%251;
    size_t size=0;
    struct iovec vec[2];
    for(int i=0;i<400;i++){
        size_t a=i%4==0?1024:(i*31%1535)+1, b=i%4==0?1:(i*53%137)+1;
        vec[0]=(struct iovec){input+P-71,a};
        vec[1]=(struct iovec){input+P-24,b};
        CHECK(size+a+b<CAP);
        CHECK(writev(i&1?fd:copy,vec,2)==(ssize_t)(a+b));
        memcpy(expected+size,vec[0].iov_base,a);
        memcpy(expected+size+a,vec[1].iov_base,b);
        size+=a+b;
    }
    struct stat st;
    CHECK(lseek(copy,0,SEEK_CUR)==(off_t)size && !fstat(fd,&st) && st.st_size==(off_t)size);
    CHECK(pread(ro,bytes,size,0)==(ssize_t)size && !memcmp(bytes,expected,size));
    CHECK(writev(ro,vec,2)==-1 && errno==EBADF);
    CHECK(!ftruncate(fd,3*P+600));
    CHECK(fcntl(copy,F_SETFL,O_APPEND)==0 && !lseek(fd,0,SEEK_SET));
    vec[0]=(struct iovec){input,9};
    vec[1]=(struct iovec){input+9,8};
    CHECK(writev(fd,vec,2)==17 && lseek(copy,0,SEEK_CUR)==3*P+617);
    CHECK(!fcntl(copy,F_SETFL,0));
    unsigned char *map=mmap(NULL,P,PROT_READ|PROT_WRITE,MAP_SHARED,fd,3*P);
    CHECK(map!=MAP_FAILED && !memcmp(map+600,input,17));
    vec[0]=(struct iovec){map+600,9};
    vec[1]=(struct iovec){map+609,8};
    CHECK(writev(copy,vec,2)==17 && !memcmp(map+617,input,17));
    CHECK(!munmap(map,P));
    vec[0]=(struct iovec){input+1,11};
    vec[1]=(struct iovec){input+12,29};
    CHECK(writev(fd,vec,2)==40);
    CHECK(pread(copy,bytes,40,3*P+634)==40 && !memcmp(bytes,input+1,40));
    CHECK(lseek(fd,3*P+P-12,SEEK_SET)==4*P-12 && writev(copy,vec,2)==40);
    CHECK(pread(ro,bytes,P,3*P)==P && !memcmp(bytes+P-12,input+1,12));
    for(int i=674;i<P-12;i++) CHECK(bytes[i]==0);
    CHECK(!close(ro) && !close(copy) && !close(fd));
    puts("PAIR APPEND PASS dual inputs, shared offset, append, truncate, mapping, holes");
    return 0;
}
