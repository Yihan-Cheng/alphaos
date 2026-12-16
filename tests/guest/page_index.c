// Run on an independent writable ext4 image, with memfd and SysV IPC.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/shm.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef SEEK_DATA
#define SEEK_DATA 3
#define SEEK_HOLE 4
#endif

#define CHECK(x) do { if (!(x)) { printf("INDEX FAIL line=%d errno=%d\n", __LINE__, errno); _exit(1); } } while (0)

enum { PAGE = 4096, SIZE = 96 * PAGE };
static unsigned char expected[SIZE], data[SIZE];

static void contents(int fd, int len) {
    memset(data, 0xff, sizeof data);
    CHECK(pread(fd, data, sizeof data, 0) == len);
    CHECK(!memcmp(data, expected, len));
}

static void regular(void) {
    int fd = open("/cross", O_CREAT|O_TRUNC|O_RDWR, 0600);
    CHECK(fd >= 0);
    for (int i = 0; i < SIZE; ++i) expected[i] = (i * 31 + i / PAGE + 1) % 251;
    CHECK(write(fd, expected, 20*PAGE) == 20*PAGE);
    CHECK(pwrite(fd, expected+70*PAGE, 26*PAGE, 70*PAGE) == 26*PAGE);
    CHECK(pwrite(fd, expected+20*PAGE, 50*PAGE, 20*PAGE) == 50*PAGE);
    contents(fd, SIZE);
    for (int i = 0; i < 73; ++i) {
        int offset = i * 17903 % (SIZE - 4*PAGE);
        int len = (i % 3 + 1)*PAGE + 97;
        memset(expected+offset, 50+i, len);
        CHECK(pwrite(fd, expected+offset, len, offset) == len);
        CHECK(pread(fd, data, len, offset) == len && !memcmp(data, expected+offset, len));
    }
    CHECK(fsync(fd) == 0 && lseek(fd, 0, SEEK_CUR) == 20*PAGE);
    contents(fd, SIZE);
    int cut = PAGE*17+7;
    CHECK(!ftruncate(fd, cut));
    contents(fd, cut);
    CHECK(!ftruncate(fd, SIZE));
    memset(expected+cut, 0, SIZE-cut);
    contents(fd, SIZE);
    CHECK(!fsync(fd) && !close(fd));
    puts("INDEX ext4 PASS");
}

static void memory(void) {
    int fd = syscall(SYS_memfd_create, "pages", 0);
    CHECK(fd >= 0);
    memset(expected, 0x35, SIZE);
    CHECK(write(fd, expected, SIZE) == SIZE);
    CHECK(!fallocate(fd, 3, PAGE*8, PAGE*3));
    memset(expected+8*PAGE, 0, 3*PAGE);
    CHECK(lseek(fd, 0, SEEK_HOLE) == 8*PAGE);
    CHECK(lseek(fd, 8*PAGE, SEEK_DATA) == 11*PAGE);
    contents(fd, SIZE);
    CHECK(!fallocate(fd, 0, 8*PAGE, 3*PAGE));
    CHECK(lseek(fd, 0, SEEK_HOLE) == SIZE);
    CHECK(!ftruncate(fd, 3*PAGE+81));
    CHECK(!ftruncate(fd, SIZE));
    memset(expected+3*PAGE+81, 0, SIZE-3*PAGE-81);
    contents(fd, SIZE);
    off_t far = (off_t)1 << 34;
    CHECK(pwrite(fd, "z", 1, far) == 1);
    CHECK(lseek(fd, SIZE, SEEK_DATA) == far);
    CHECK(pread(fd, data, 2, far - 1) == 2 && data[0] == 0 && data[1] == 'z');
    struct stat st;
    CHECK(!fstat(fd, &st) && st.st_blocks == 5*(PAGE/512));
    CHECK(!close(fd));
    puts("INDEX memfd PASS");
}

static void shared(void) {
    int id = shmget(IPC_PRIVATE, SIZE, IPC_CREAT|0600);
    CHECK(id >= 0);
    unsigned char *p = shmat(id, NULL, 0);
    CHECK(p != (void *)-1);
    for (int i = 0; i < SIZE; ++i) CHECK(!p[i]);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        unsigned char *q = shmat(id, NULL, 0);
        CHECK(q != (void *)-1);
        for (int i = 0; i < SIZE; i += PAGE) q[i] = i/PAGE+1;
        CHECK(!shmdt(q));
        _exit(0);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    for (int i = 0; i < SIZE; i += PAGE) CHECK(p[i] == i/PAGE+1);
    CHECK(!shmdt(p) && !shmctl(id, IPC_RMID, NULL));
    puts("INDEX shared PASS");
}

int main(void) {
    setbuf(stdout, NULL);
    alarm(60);
    regular();
    memory();
    shared();
    puts("INDEX PASS");
    return 0;
}
