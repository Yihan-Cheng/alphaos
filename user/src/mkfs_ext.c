/* Library: lwext4 via PACTHEMAN123/ext4fs @ 6de4d23. See THIRD_PARTY.md. */
// SPDX-License-Identifier: GPL-3.0-or-later
// Standalone ext3/ext4 formatter using the repository's lwext4 library.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/random.h>
#include <sys/stat.h>
#include <unistd.h>

#include <ext4.h>
#include <ext4_mkfs.h>
#include "file_dev.h"

int main(int argc, char **argv)
{
    const char *command = strrchr(argv[0], '/');
    command = command ? command + 1 : argv[0];
    const int type = strcmp(command, "mkfs.ext3") == 0 ? F_SET_EXT3 : F_SET_EXT4;
    struct ext4_mkfs_info info = { .block_size = 4096, .journal = true };
    bool force = false;
    int opt;

    while ((opt = getopt(argc, argv, "Fqb:L:")) != -1) {
        switch (opt) {
        case 'F':
            force = true;
            break;
        case 'q':
            break;
        case 'b':
            if (!strcmp(optarg, "1024"))
                info.block_size = 1024;
            else if (!strcmp(optarg, "2048"))
                info.block_size = 2048;
            else if (!strcmp(optarg, "4096"))
                info.block_size = 4096;
            else {
                fprintf(stderr, "%s: unsupported block size %s\n", command, optarg);
                return EXIT_FAILURE;
            }
            break;
        case 'L':
            info.label = optarg;
            break;
        default:
            return EXIT_FAILURE;
        }
    }
    if (optind + 1 != argc) {
        fprintf(stderr, "usage: %s [-Fq] [-b block-size] [-L label] device\n", command);
        return EXIT_FAILURE;
    }

    const char *path = argv[optind];
    struct stat st;
    if (stat(path, &st) != 0) {
        perror(path);
        return EXIT_FAILURE;
    }
    if (!S_ISBLK(st.st_mode) && !(force && S_ISREG(st.st_mode))) {
        fprintf(stderr, "%s: expected a block device or -F with a regular image\n", path);
        return EXIT_FAILURE;
    }
    if (getrandom(info.uuid, sizeof(info.uuid), 0) != sizeof(info.uuid)) {
        fputs("mkfs: could not generate a filesystem UUID\n", stderr);
        return EXIT_FAILURE;
    }
    info.uuid[6] = (info.uuid[6] & 0x0f) | 0x40;
    info.uuid[8] = (info.uuid[8] & 0x3f) | 0x80;

    struct ext4_fs fs = {0};
    file_dev_name_set(path);
    int error = ext4_mkfs(&fs, file_dev_get(), &info, type);
    if (error != EOK) {
        fprintf(stderr, "%s: formatting %s failed with error %d\n", command, path, error);
        return EXIT_FAILURE;
    }
    return EXIT_SUCCESS;
}
