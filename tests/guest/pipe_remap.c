// A blocked syscall must revalidate its buffer before committing pipe data.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <sys/mman.h>
#include <unistd.h>
#include <sys/uio.h>
#include <string.h>

static int data[2], ready[2], writing, saved;
static ssize_t result;
static char *page;
static char fill[4096];

#define CHECK(x) do { if (!(x)) { printf("REMAP FAIL line=%d errno=%d n=%ld saved=%d\n", \
    __LINE__, errno, (long)result, saved); return 1; } } while (0)

static void *worker(void *unused) {
    (void)unused;
    if (write(ready[1], "q", 1) != 1) return (void *)1;
    char extra = 'A';
    struct iovec v[] = {{page,1},{&extra,1}};
    if (writing < 2) result = writing ? write(data[1], page, 1) : read(data[0], page, 1);
    else result = (writing & 1) ? writev(data[1], v, 2) : readv(data[0], v, 2);
    saved = errno;
    return NULL;
}

int main(void) {
    alarm(10);
    page = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(page != MAP_FAILED);
    *page = 'X';
    for (writing = 0; writing < 4; ++writing) {
        pthread_t t;
        char ch;
        void *ret;
        CHECK(pipe(data) == 0 && pipe(ready) == 0);
        if (writing & 1) {
            CHECK(fcntl(data[1], F_SETFL, O_NONBLOCK) == 0);
            ssize_t n;
            while ((n = write(data[1], fill, sizeof(fill))) > 0) {}
            CHECK(n == -1 && errno == EAGAIN);
            while ((n = write(data[1], fill, 1)) > 0) {}
            CHECK(n == -1 && errno == EAGAIN);
            CHECK(fcntl(data[1], F_SETFL, 0) == 0);
        }
        result = saved = 0;
        CHECK(pthread_create(&t, NULL, worker, NULL) == 0);
        CHECK(read(ready[0], &ch, 1) == 1 && ch == 'q');
        sched_yield();
        CHECK(mprotect(page, 4096, PROT_NONE) == 0);
        if (writing & 1) CHECK(read(data[0], fill, sizeof(fill)) > 0);
        else CHECK(write(data[1], "Z", 1) == 1);
        CHECK(pthread_join(t, &ret) == 0 && ret == NULL);
        CHECK(result == -1 && saved == EFAULT);
        CHECK(mprotect(page, 4096, PROT_READ | PROT_WRITE) == 0 && *page == 'X');
        if (!(writing & 1)) CHECK(read(data[0], &ch, 1) == 1 && ch == 'Z');
        for (int i = 0; i < 2; ++i) { close(data[i]); close(ready[i]); }
    }
    CHECK(pipe(data)==0);
    char a[3]="..", b[3]="..";
    struct iovec parts[]={{a,2},{b,2}};
    CHECK(write(data[1],"x",1)==1);
    CHECK(readv(data[0],parts,2)==1 && a[0]=='x' && a[1]=='.' && b[0]=='.');
    CHECK(write(data[1],"yz",2)==2);
    CHECK(readv(data[0],parts,2)==2 && !memcmp(a,"yz",2) && b[0]=='.');
    CHECK(writev(data[1],parts,2)==4);
    CHECK(read(data[0],fill,4)==4 && !memcmp(fill,"yz..",4));
    CHECK(fcntl(data[1], F_SETFL, O_NONBLOCK)==0);
    memset(fill,0x42,sizeof fill);
    ssize_t n;
    while ((n=write(data[1],fill,sizeof fill))>0) {}
    while ((n=write(data[1],fill,1))>0) {}
    CHECK(n==-1 && errno==EAGAIN);
    CHECK(read(data[0],fill,2)==2);
    CHECK(writev(data[1],parts,2)==-1 && errno==EAGAIN);
    CHECK(write(data[1],"ok",2)==2);
    close(data[0]);close(data[1]);
    puts("PIPE VECTOR PASS short read, exact prefix, atomic write and remapped buffers");
    alarm(0);
    puts("REMAP PASS blocked reader + writer EFAULT; byte retained");
    return 0;
}
