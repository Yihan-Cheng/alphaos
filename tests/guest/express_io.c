#include <assert.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <sys/stat.h>
#include <sys/mount.h>
#include <sys/shm.h>

static long micros(void) {
    struct timespec t;
    assert(clock_gettime(CLOCK_MONOTONIC, &t) == 0);
    return t.tv_sec * 1000000L + t.tv_nsec / 1000;
}

static unsigned char data[65536], buf[65536];
int main(void) {
    const char *path = "/var/tmp/express";
    for (int i = 0; i < sizeof data; i++) data[i] = i * 37 + 11;
    int fd = open(path, O_CREAT | O_RDWR | O_EXCL, 0600);
    assert(fd >= 0 && write(fd, data, sizeof data) == sizeof data);
    assert(unlink(path) == 0 && access(path, F_OK) < 0);
    struct stat st;
    assert(fstat(fd, &st) == 0 && st.st_nlink == 0);
    assert(pread(fd, buf, 5000, 4093) == 5000 && !memcmp(buf, data + 4093, 5000));
    assert(pread(fd, buf, 5000, 65533) == 3 && !memcmp(buf, data + 65533, 3));
    for (int round = 0; round < 5; round++) {
        long start = micros();
        for (int i = 0; i < 1024; i++) {
            assert(lseek(fd, 0, SEEK_SET) == 0);
            assert(read(fd, buf, sizeof buf) == sizeof buf);
        }
        long rd = micros() - start;
        assert(!memcmp(buf, data, sizeof buf));
        char names[512][40];
        for (int i = 0; i < 512; i++) {
            snprintf(names[i], 40, "/var/tmp/ex%d", i);
            int f = open(names[i], O_CREAT | O_EXCL | O_RDWR, 0600);
            assert(f >= 0 && write(f, data, 4096) == 4096 && !close(f));
        }
        start = micros();
        for (int i = 0; i < 512; i++) assert(!unlink(names[i]));
        long del = micros() - start;
        int p[2];
        start = micros();
        for (int i = 0; i < 1024; i++) {
            assert(!pipe(p));
            assert(write(p[1], data, 1) == 1 && read(p[0], buf, 1) == 1 && buf[0] == data[0]);
            assert(!close(p[1]) && !close(p[0]));
        }
        long pipes = micros() - start;
        assert(!pipe(p));
        assert(write(p[1], data, 4000) == 4000 && read(p[0], buf, 2000) == 2000);
        assert(write(p[1], data + 4000, 8192) == 8192);
        assert(read(p[0], buf + 2000, 10192) == 10192 && !memcmp(buf, data, 12192));
        assert(!close(p[1]) && read(p[0], buf, 1) == 0 && !close(p[0]));
        printf("EXPRESS us %ld %ld %ld\n", rd, del, pipes);
    }
    assert(!close(fd));
    fd = open(path, O_CREAT | O_RDWR | O_EXCL, 0600);
    assert(fd >= 0);
    assert(pwrite(fd, data, 7, 8192) == 7);
    assert(pread(fd, buf, sizeof buf, 0) == 8199);
    for (int i = 0; i < 8192; i++) assert(!buf[i]);
    assert(!memcmp(buf + 8192, data, 7));
    assert(pwrite(fd, data, 4096, 0) == 4096);
    assert(!ftruncate(fd, 13) && !ftruncate(fd, 12288));
    assert(pread(fd, buf, sizeof buf, 0) == 12288);
    assert(!memcmp(buf, data, 13));
    for (int i = 13; i < 12288; i++) assert(!buf[i]);
    assert(!ftruncate(fd, 0) && !close(fd) && !unlink(path));
    int id = shmget(IPC_PRIVATE, 8192, IPC_CREAT | 0600);
    assert(id >= 0);
    volatile char *x = shmat(id, NULL, 0), *y = shmat(id, NULL, 0);
    assert(x != (void *)-1 && y != (void *)-1);
    assert(!x[0] && !y[4096]);
    x[0] = 12;
    y[4096] = 23;
    assert(y[0] == 12 && x[4096] == 23);
    assert(!shmdt((void *)x) && !shmdt((void *)y) && !shmctl(id, IPC_RMID, NULL));
    // Creating through a bind mount must publish into the underlying
    // directory. A removal through either view must hide both names.
    assert(!mkdir("/var/tmp/orig", 0755) && !mkdir("/var/tmp/alias", 0755));
    assert(!mount("/var/tmp/orig", "/var/tmp/alias", NULL, MS_BIND, NULL));
    fd = open("/var/tmp/alias/new", O_CREAT | O_EXCL | O_RDWR, 0644);
    assert(fd >= 0 && !access("/var/tmp/orig/new", F_OK));
    assert(!unlink("/var/tmp/orig/new") && access("/var/tmp/alias/new", F_OK) < 0);
    assert(!close(fd) && !umount("/var/tmp/alias"));
    assert(!rmdir("/var/tmp/orig") && !rmdir("/var/tmp/alias"));
    puts("EXPRESS PASS");
}
