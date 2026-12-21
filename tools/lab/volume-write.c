// Linux guest only. Try one aligned write at the requested MiB offset on
// inherited fd 9. A failure to seek, open or flush is not a refused write.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    struct stat identity;
    _Alignas(4096) unsigned char page[4096];
    int flags = fcntl(9, F_GETFL);
    if (argc != 2 || argv[1][0] < '0' || argv[1][0] > '3' || argv[1][1] ||
        fstat(9, &identity) || !S_ISBLK(identity.st_mode) || flags == -1 ||
        fcntl(9, F_SETFL, flags | O_DIRECT) ||
        fread(page, 1, sizeof(page), stdin) != sizeof(page) ||
        fgetc(stdin) != EOF || ferror(stdin))
        return 2;
    off_t offset = (argv[1][0] - '0') * 1024 * 1024;
    ssize_t n = pwrite(9, page, sizeof(page), offset);
    if (n < 0) {
        switch (errno) {
        case EIO: fputs("pwrite:EIO\n", stderr); break;
        case ENODEV: fputs("pwrite:ENODEV\n", stderr); break;
        case ENXIO: fputs("pwrite:ENXIO\n", stderr); break;
        case EROFS: fputs("pwrite:EROFS\n", stderr); break;
        case ENOSPC: fputs("pwrite:ENOSPC\n", stderr); break;
        default: fprintf(stderr, "pwrite:unexpected-%d\n", errno); return 2;
        }
        return 1;
    }
    if (n != (ssize_t)sizeof(page) || fsync(9))
        return 3;
    return 0;
}
