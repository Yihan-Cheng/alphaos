// Run on a private ext4 volume. /scatter starts as 24 pages of 0xa5.
// Extract all three output files after shutdown for an independent disk check.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { \
    printf("WRITEBACK FAIL line=%d errno=%d %s\n", __LINE__, errno, #x); \
    _exit(1); \
} } while (0)

enum { PAGE = 4096, PAGES = 33, CUT = 18 * PAGE + 123 };
static unsigned char page[PAGE];

static void fill(unsigned index) {
    for (unsigned j = 0; j < PAGE; ++j)
        page[j] = (index * 19 + j * 7 + 1) % 251;
}

static void writers(int fd) {
    pid_t ids[4];
    for (int k = 0; k < 4; ++k) {
        ids[k] = fork();
        CHECK(ids[k] >= 0);
        if (!ids[k]) {
            for (int i = k; i < PAGES; i += 4) {
                fill(i);
                CHECK(pwrite(fd, page, PAGE, i * PAGE) == PAGE);
                if (i == k) CHECK(fsync(fd) == 0);
            }
            _exit(0);
        }
    }
    for (int k = 0; k < 4; ++k) {
        int status;
        CHECK(waitpid(ids[k], &status, 0) == ids[k]);
        CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    }
}

int main(void) {
    setbuf(stdout, NULL);
    alarm(45);
    int fd = open("/growing", O_RDWR | O_CREAT | O_TRUNC, 0600);
    CHECK(fd >= 0 && lseek(fd, 31, SEEK_SET) == 31);
    int gap = open("/gap-data", O_CREAT | O_TRUNC | O_RDWR, 0600);
    CHECK(gap >= 0);
    CHECK(pwrite(gap, "marker", 6, 10 * PAGE + 7) == 6 && fsync(gap) == 0);
    CHECK(lseek(gap, 0, SEEK_END) == 10 * PAGE + 13);
    CHECK(ftruncate(gap, 12 * PAGE + 5) == 0);
    CHECK(lseek(gap, 0, SEEK_END) == 12 * PAGE + 5);
    CHECK(fsync(gap) == 0 && close(gap) == 0);
    puts("WRITEBACK gap + extension PASS");
    writers(fd);
    CHECK(lseek(fd, 0, SEEK_CUR) == 31);
    CHECK(fsync(fd) == 0);
    unsigned char got[PAGE];
    for (int i = PAGES - 1; i >= 0; --i) {
        fill(i);
        CHECK(pread(fd, got, PAGE, i * PAGE) == PAGE);
        CHECK(!memcmp(page, got, PAGE));
    }
    CHECK(rename("/growing", "/merged") == 0);
    CHECK(ftruncate(fd, CUT) == 0);
    CHECK(pread(fd, got, 1, CUT) == 0);
    CHECK(pwrite(fd, "tail", 4, CUT + 127) == 4);
    CHECK(fsync(fd) == 0 && lseek(fd, 0, SEEK_END) == CUT + 131);
    CHECK(pread(fd, got, PAGE, CUT) == 131);
    memset(page, 0, 127);
    CHECK(!memcmp(got, page, 127) && !memcmp(got + 127, "tail", 4));
    CHECK(close(fd) == 0);
    puts("WRITEBACK concurrent + truncate PASS");

    fd = open("/scatter", O_RDWR);
    CHECK(fd >= 0 && lseek(fd, 0, SEEK_END) == 24 * PAGE);
    for (int i = 0; i < 24; ++i) {
        if (i == 0 || i == 3 || i == 15 || i == 23) continue;
        fill(i);
        CHECK(pwrite(fd, page, PAGE, i * PAGE) == PAGE);
    }
    CHECK(fdatasync(fd) == 0);
    CHECK(pwrite(fd, "1234", 4, 11 * PAGE - 2) == 4);
    CHECK(fsync(fd) == 0 && close(fd) == 0);
    puts("WRITEBACK PASS");
    return 0;
}
