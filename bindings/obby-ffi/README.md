# obby-ffi

**Write the interface. This handles IRC.**

This is an IRCv3 engine for C, C++ and every language that can call C. It speaks the protocol, logs in,
and keeps the channels, members and messages, so you can start with the part that people see.

Every [release](https://github.com/obbyworld/obby-client/releases) has an archive for each platform,
with the header, a static library and a shared one. A static library needs what your system offers:
`-framework CoreFoundation -framework Security` on macOS, `-lpthread -ldl -lm` on Linux.

## A whole client

This program joins a channel, prints what happens, and connects again when the connection is lost.

```c
#include <netdb.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#include "obby_ffi.h"

static uint64_t milliseconds(clockid_t clock) {
    struct timespec time;
    clock_gettime(clock, &time);
    return (uint64_t)time.tv_sec * 1000 + (uint64_t)time.tv_nsec / 1000000;
}
#define NOW milliseconds(CLOCK_MONOTONIC), milliseconds(CLOCK_REALTIME)

static int dial(const char *host, const char *port) {
    struct addrinfo hints = {.ai_socktype = SOCK_STREAM}, *found = NULL;
    int fd = -1;
    if (getaddrinfo(host, port, &hints, &found) != 0) return -1;
    for (struct addrinfo *at = found; at != NULL && fd < 0; at = at->ai_next) {
        fd = socket(at->ai_family, at->ai_socktype, at->ai_protocol);
        if (fd >= 0 && connect(fd, at->ai_addr, at->ai_addrlen) != 0) {
            close(fd);
            fd = -1;
        }
    }
    freeaddrinfo(found);
    return fd;
}

/* Writes everything that waits. When a write fails, what the server said before it hung up still waits
   to be read, and the read after that says that the connection is gone. */
static void flush(obby_client_t *irc, int fd) {
    for (;;) {
        obby_bytes_t line = obby_client_poll_transmit(irc);
        if (line.len == 0) return;
        size_t done = 0;
        ssize_t wrote = 1;
        while (done < line.len && wrote > 0) {
            wrote = write(fd, line.ptr + done, line.len - done);
            if (wrote > 0) done += (size_t)wrote;
        }
        obby_client_free_bytes(line);
    }
}

/* One connection, until it ends. */
static void talk(obby_client_t *irc) {
    int fd = dial("irc.example.org", "6667");
    if (fd < 0) return;
    obby_client_handle_connected(irc, false, NOW);
    for (bool alive = true; alive;) {
        char *events = obby_client_poll_events_json(irc);
        if (strstr(events, "{\"type\":\"registered\"")) {
            obby_client_send(irc, "{\"type\":\"join\",\"channel\":\"#obby\"}", NOW);
        }
        if (strcmp(events, "[]") != 0) puts(events);
        fflush(stdout);
        alive = strstr(events, "{\"type\":\"link_dead\"") == NULL;
        obby_client_free_string(events);
        flush(irc, fd);

        uint64_t due = 0, now = milliseconds(CLOCK_MONOTONIC);
        int wait = -1;
        if (obby_client_poll_timeout(irc, &due)) wait = due > now ? (int)(due - now) : 0;
        struct pollfd readable = {.fd = fd, .events = POLLIN};
        if (alive && poll(&readable, 1, wait) > 0) {
            uint8_t buffer[8192];
            ssize_t length = read(fd, buffer, sizeof buffer);
            alive = length > 0;
            if (alive) obby_client_handle_bytes(irc, buffer, (size_t)length, NOW);
        }
        obby_client_tick(irc, NOW);
    }
    close(fd);
}

int main(void) {
    /* without this, a write to a connection that is gone ends the program */
    signal(SIGPIPE, SIG_IGN);
    const char *reconnect = "{\"type\":\"reconnect_after\",\"after_ms\":";
    obby_client_t *irc = obby_client_new("{\"nick\":\"mynick\"}");
    /* nothing asks for a retry after a refused login, for example, and then we stop */
    for (bool again = true; again;) {
        talk(irc);
        obby_client_handle_disconnected(irc);
        char *events = obby_client_poll_events_json(irc);
        const char *after = strstr(events, reconnect);
        again = after != NULL;
        if (again) sleep((unsigned)(strtoull(after + strlen(reconnect), NULL, 10) / 1000));
        obby_client_free_string(events);
    }
    obby_client_free(irc);
}
```

This one uses plain TCP and finds events in the text, so it needs no other library. In your program,
read the events with a JSON library, and use one to write a command that holds what a person typed.
For TLS on port 6697, wrap the socket and pass `true` to `obby_client_handle_connected`.

[llms.txt](https://obbyworld.github.io/obby-client/llms.txt) lists the fields of every command and event.
The header says what each function does and who frees what. Use one handle from one thread at a time.
When the engine cannot read your JSON, `obby_client_last_error` names the field.

## Build from source

`cargo build -p obby-ffi --release` writes the libraries to `target/release`. The header is
[`include/obby_ffi.h`](include/obby_ffi.h).
