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
#include <string.h>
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

static int listen_on(const char *ip, unsigned short port) {
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    check(fd >= 0, "socket");
    const struct sockaddr_in address = {
        .sin_family = AF_INET,
        .sin_addr.s_addr = inet_addr(ip),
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

static uint64_t boot_ns(void) {
    struct timespec now;
    check(clock_gettime(CLOCK_BOOTTIME, &now) == 0, "sample guest clock");
    return (uint64_t)now.tv_sec * 1000000000 + now.tv_nsec;
}

// The witness always uses the private TAP address. In the direct trial
// the data socket accepts only the opposite slice's ingress attachment.
static void streams(uint64_t boot, const char *address, unsigned short port,
                    const char *ingress) {
    enum { LISTENERS = 3, SLOTS = 64 };
    struct pollfd fds[SLOTS] = {
        { .fd = listen_on(address, port), .events = POLLIN },
        { .fd = listen_on("198.18.250.2", 8011), .events = POLLIN },
        // The direct trial routes the executor's TCP check through the TAP.
        // It must never count as a forwarded connection or a data request.
        { .fd = port == 8090 ? listen_on(address, 8080) : -1, .events = POLLIN },
    };
    uint64_t requests = 0, connections = 0, last = 0, at = 0;
    uint64_t input[SLOTS] = {0};
    size_t used[SLOTS] = {0};
    int witness[SLOTS] = {0};
    for (int i = LISTENERS; i < SLOTS; i++) fds[i].fd = -1;
    for (;;) {
        int ready = poll(fds, SLOTS, -1);
        if (ready < 0 && errno == EINTR) continue;
        check(ready > 0, "stream poll");
        if (fds[2].revents) close(from(fds[2].fd, "198.18.250.1"));
        for (int i = 0; i < 2; i++) {
            if (!fds[i].revents) continue;
            int j = LISTENERS;
            while (j < SLOTS && fds[j].fd >= 0) j++;
            check(j < SLOTS, "stream capacity");
            const char *peer = i ? "198.18.250.1" : ingress;
            fds[j] = (struct pollfd){.fd = from(fds[i].fd, peer), .events = POLLIN};
            used[j] = 0;
            witness[j] = i;
            if (!i) connections++;
        }
        for (int i = LISTENERS; i < SLOTS; i++) {
            if (!fds[i].revents) continue;
            ssize_t n = recv(fds[i].fd, (char *)&input[i] + used[i],
                             sizeof input[i] - used[i], 0);
            if (n < 0 && errno == EINTR) continue;
            if (n > 0) {
                used[i] += (size_t)n;
                if (used[i] < sizeof input[i]) continue;
                used[i] = 0;
                uint64_t tag = be64toh(input[i]);
                check((tag == 0) == witness[i], "stream type");
                uint64_t now = boot_ns();
                if (!witness[i]) {
                    requests++;
                    last = tag;
                    at = now;
                }
                uint64_t reply[] = {input[i], htobe64(boot), htobe64(now),
                                    htobe64(requests), htobe64(connections),
                                    htobe64(last), htobe64(at)};
                // A stream can disappear during the cut. The accounting
                // precedes the write, so even a lost reply is observable.
                if (send(fds[i].fd, reply, sizeof reply, MSG_NOSIGNAL) == sizeof reply)
                    continue;
            } else if (n < 0) {
                check(errno == ECONNRESET, "stream read");
            }
            close(fds[i].fd);
            fds[i].fd = -1;
        }
    }
}

int main(int argc, char **argv) {
    uint64_t boot, requests = 0, connections = 0;
    check(getrandom(&boot, sizeof boot, 0) == sizeof boot, "guest nonce");
    if (argc == 2 && !strcmp(argv[1], "streams"))
        streams(boot, "198.18.250.2", 8010, "198.18.250.1");
    if (argc == 2 && !strcmp(argv[1], "first"))
        streams(boot, "10.128.0.2", 8090, "10.128.0.67");
    if (argc == 2 && !strcmp(argv[1], "second"))
        streams(boot, "10.128.0.66", 8090, "10.128.0.3");
    check(argc == 1, "probe mode");
    // The single-guest trial runs two tagged exchanges on one connection.
    struct pollfd fds[] = {
        { .fd = listen_on("10.128.0.67", 8010), .events = POLLIN },
        { .fd = listen_on("10.128.0.67", 8011), .events = POLLIN },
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
        uint64_t ns = boot_ns();
        uint64_t frame[] = {
            htobe64(tag), htobe64(boot), htobe64(ns),
            htobe64(requests), htobe64(connections),
        };
        check(send(fd, frame, sizeof frame, MSG_NOSIGNAL) == sizeof frame, "reply");
        if (witness) close(fd);
    }
}
