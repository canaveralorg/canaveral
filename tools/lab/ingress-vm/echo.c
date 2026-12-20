// Fixed probe for the isolated KVM ingress trial. The witness reads the
// counters without passing through ingress or changing either counter.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <endian.h>
#include <errno.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/random.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static void check(int ok, const char *what) {
    if (!ok) {
        perror(what);
        exit(1);
    }
}

static int listen_on(unsigned short port) {
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    check(fd >= 0, "socket");
    const struct sockaddr_in address = {
        .sin_family = AF_INET,
        .sin_addr.s_addr = inet_addr("10.128.0.67"),
        .sin_port = htons(port),
    };
    check(bind(fd, (const struct sockaddr *)&address, sizeof address) == 0, "bind");
    check(listen(fd, 4) == 0, "listen");
    return fd;
}

static int from(int fd, const char *expected) {
    struct sockaddr_in peer;
    socklen_t len = sizeof peer;
    int client = accept4(fd, (struct sockaddr *)&peer, &len, SOCK_CLOEXEC);
    check(client >= 0, "accept");
    check(len == sizeof peer && peer.sin_family == AF_INET &&
          peer.sin_addr.s_addr == inet_addr(expected), "unexpected peer");
    return client;
}

// The parent runs two tagged exchanges on the same connection. Drain any
// unexpected data before replying to a simultaneous witness query.
int main(void) {
    uint64_t boot, requests = 0, connections = 0;
    check(getrandom(&boot, sizeof boot, 0) == sizeof boot, "guest nonce");
    struct pollfd fds[] = {
        { .fd = listen_on(8010), .events = POLLIN },
        { .fd = listen_on(8011), .events = POLLIN },
        { .fd = -1, .events = POLLIN },
    };
    for (;;) {
        int ready = poll(fds, 3, -1);
        if (ready < 0 && errno == EINTR) continue;
        check(ready > 0, "poll");
        if (fds[0].revents) {
            int client = from(fds[0].fd, "10.128.0.6");
            if (++connections == 1) fds[2].fd = client;
            else close(client);
            continue;
        }
        int witness = !fds[2].revents;
        int fd = witness ? from(fds[1].fd, "10.128.0.66") : fds[2].fd;
        uint8_t tag;
        ssize_t n = recv(fd, &tag, 1, 0);
        if (!witness && (n == 0 || (n < 0 && errno == ECONNRESET))) {
            close(fd);
            fds[2].fd = -1;
            continue;
        }
        check(n == 1 && (!witness || !tag), "read request");
        if (!witness) ++requests;
        struct timespec now;
        check(clock_gettime(CLOCK_BOOTTIME, &now) == 0, "sample guest clock");
        uint64_t ns = (uint64_t)now.tv_sec * 1000000000 + now.tv_nsec;
        uint64_t frame[] = {
            htobe64(tag), htobe64(boot), htobe64(ns),
            htobe64(requests), htobe64(connections),
        };
        check(send(fd, frame, sizeof frame, MSG_NOSIGNAL) == sizeof frame, "reply");
        if (witness) close(fd);
    }
}
