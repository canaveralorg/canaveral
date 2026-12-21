#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static int directory_probe(void) {
    int marker = open("/config/ran", O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (marker < 0) {
        return 2;
    }
    int file = open("/media/forbidden", O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (file >= 0 || errno != EROFS) {
        return 3;
    }
    if (write(marker, "ready", 5) != 5 || close(marker) != 0) {
        return 4;
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 2 && strcmp(argv[1], "directory-probe") == 0) {
        int result = directory_probe();
        if (result != 0) {
            return result;
        }
    }
    const struct timespec run = { .tv_sec = 120, .tv_nsec = 0 };
    return nanosleep(&run, 0) != 0;
}
