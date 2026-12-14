// Offline fixture only. Compile statically and run inside the disposable image.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/magic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/vfs.h>
#include <unistd.h>

#define LIMIT (16u * 1024u * 1024u)
#define CHECK(test) do { if (!(test)) { \
    fprintf(stderr, "tmpfs check failed at line %d: %s\n", __LINE__, #test); \
    exit(1); } } while (0)

static void quotas(void) {
    unsigned long long quota, period, bytes;
    FILE *f = fopen("/sys/fs/cgroup/cpu.max", "r");
    CHECK(f && fscanf(f, "%llu %llu", &quota, &period) == 2);
    CHECK(fclose(f) == 0 && quota > 0 && quota == period);
    f = fopen("/sys/fs/cgroup/memory.max", "r");
    CHECK(f && fscanf(f, "%llu", &bytes) == 1);
    CHECK(fclose(f) == 0 && bytes == 512u * 1024u * 1024u);
}

int main(int argc, char **argv) {
    const char *tag = getenv("PROBE_ID");
    CHECK(argc == 3 && tag && strlen(tag) == 36 && !strcmp(tag, argv[2]));
    CHECK(geteuid() == 65532 && getegid() == 65532);
    quotas();
    int mount = open("/probe", O_DIRECTORY | O_NOFOLLOW | O_RDONLY);
    CHECK(mount >= 0);
    struct stat root, here, catalog;
    CHECK(stat("/", &root) == 0 && fstat(mount, &here) == 0);
    CHECK(fstatat(mount, "catalog", &catalog, AT_SYMLINK_NOFOLLOW) == 0);
    CHECK(root.st_dev != here.st_dev && catalog.st_dev == here.st_dev);
    CHECK(S_ISDIR(catalog.st_mode) && catalog.st_uid == geteuid());
    struct statfs fs;
    CHECK(fstatfs(mount, &fs) == 0 && fs.f_type == TMPFS_MAGIC);
    CHECK(fs.f_bsize > 0 && fs.f_blocks == LIMIT / fs.f_bsize);
    if (!strcmp(argv[1], "check")) {
        CHECK(fs.f_bavail > 0);
        puts("tmpfs=16MiB cpu=1 memory=512MiB");
        return 0;
    }
    const char *role = getenv("PROBE_ROLE");
    CHECK(role && !strcmp(role, "trial"));
    const char *file = ".space-probe";
    if (!strcmp(argv[1], "release")) {
        struct stat own;
        CHECK(fstatat(mount, file, &own, AT_SYMLINK_NOFOLLOW) == 0);
        CHECK(S_ISREG(own.st_mode) && own.st_uid == geteuid() && own.st_nlink == 1);
        CHECK(unlinkat(mount, file, 0) == 0);
        CHECK(fstatfs(mount, &fs) == 0 && fs.f_bavail > 0);
        return 0;
    }
    CHECK(!strcmp(argv[1], "fill") && fs.f_bavail > 0);
    int fd = openat(mount, file, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0600);
    CHECK(fd >= 0);
    static const char block[65536] = {0};
    size_t written = 0;
    while (written <= LIMIT) {
        ssize_t n = write(fd, block, sizeof(block));
        if (n < 0 && errno == ENOSPC) break;
        CHECK(n > 0);
        written += (size_t)n;
    }
    CHECK(written > 0 && written <= LIMIT && close(fd) == 0);
    CHECK(fstatfs(mount, &fs) == 0 && fs.f_bavail == 0 && fs.f_bfree == 0);
    printf("ENOSPC verified after %zu bytes, zero free blocks\n", written);
    return 0;
}
