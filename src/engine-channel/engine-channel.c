// SPDX-License-Identifier: GPL-3.0-or-later

#include "engine-channel.h"
#include "engine-channel-proto.h"
#include "daemon/machine-guid.h"

#define ENGINE_CHANNEL_VERSION 1
#define ENGINE_CHANNEL_MAX_ENGINES 8
#define ENGINE_CHANNEL_MAX_FRAME (1024 * 1024)
#define ENGINE_CHANNEL_MAX_UNSENT (4 * 1024 * 1024)
#define ENGINE_CHANNEL_READ_CHUNK (64 * 1024)
#define ENGINE_CHANNEL_DIR "engine"
#define ENGINE_CHANNEL_SOCKET "channel.sock"

#define WORKER_JOB_ACCEPT 0
#define WORKER_JOB_READ 1
#define WORKER_JOB_WRITE 2
#define WORKER_JOB_WAKE 3

#ifdef MSG_NOSIGNAL
#define ENGINE_CHANNEL_SEND_FLAGS MSG_NOSIGNAL
#else
#define ENGINE_CHANNEL_SEND_FLAGS 0
#endif

typedef struct engine_channel_engine {
    int fd;
    pid_t pid;

    // the agent answered its Hello with Welcome
    bool attached;
    bool accepts_links;

    // a Refused is queued; close once it is sent
    bool closing;

    char name[ENGINE_CHANNEL_NAME_MAX + 1];
    nd_poll_event_t events;

    struct {
        char *data;
        size_t len;
        size_t size;
    } in;

    struct {
        char *data;
        size_t len;
        size_t sent;
        size_t size;
    } out;

    struct engine_channel_engine *prev, *next;
} ENGINE_CHANNEL_ENGINE;

static struct {
    nd_poll_t *ndpl;
    int listen_fd;
    int pipe[2];
    uid_t euid;
    size_t attached;
    char path[sizeof(((struct sockaddr_un *)NULL)->sun_path)];
    ENGINE_CHANNEL_ENGINE *engines;
} ec = {
    .listen_fd = -1,
    .pipe = { -1, -1 },
};

// nd_poll needs a non-NULL data pointer for every descriptor
static const char listener_marker = 'L';
static const char pipe_marker = 'P';

// --------------------------------------------------------------------------------------------------------------------
// engines

static void engine_set_events(ENGINE_CHANNEL_ENGINE *e, nd_poll_event_t events) {
    if (e->events == events)
        return;

    e->events = events;
    nd_poll_upd(ec.ndpl, e->fd, events);
}

static void engine_close(ENGINE_CHANNEL_ENGINE *e, const char *why) {
    if (e->attached) {
        nd_log(NDLS_DAEMON, NDLP_INFO,
               "ENGINE CHANNEL: engine '%s' (pid %d) detached: %s",
               e->name, (int)e->pid, why);
        ec.attached--;
    }

    nd_poll_del(ec.ndpl, e->fd);
    close(e->fd);

    DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(ec.engines, e, prev, next);
    freez(e->in.data);
    freez(e->out.data);
    freez(e);
}

static void engine_protocol_error(ENGINE_CHANNEL_ENGINE *e, const char *why) {
    if (!e->attached) {
        nd_log_limit_static_global_var(erl, 10, 0);
        nd_log_limit(&erl, NDLS_DAEMON, NDLP_WARNING,
                     "ENGINE CHANNEL: closing a connection (pid %d) before it attached: %s",
                     (int)e->pid, why);
    }

    engine_close(e, why);
}

// Returns false when the engine was closed.
static bool engine_flush(ENGINE_CHANNEL_ENGINE *e) {
    while (e->out.sent < e->out.len) {
        ssize_t rc = send(e->fd, &e->out.data[e->out.sent], e->out.len - e->out.sent, ENGINE_CHANNEL_SEND_FLAGS);
        if (rc < 0) {
            if (errno == EINTR)
                continue;

            if (errno == EAGAIN || errno == EWOULDBLOCK)
                break;

            engine_close(e, "write failed");
            return false;
        }

        e->out.sent += (size_t)rc;
    }

    if (e->out.sent == e->out.len) {
        e->out.sent = e->out.len = 0;

        if (e->closing) {
            engine_close(e, "refused");
            return false;
        }

        engine_set_events(e, ND_POLL_READ);
    }
    else {
        // a Refused is the last frame; stop reading while it waits to be sent
        engine_set_events(e, e->closing ? ND_POLL_WRITE : (ND_POLL_READ | ND_POLL_WRITE));
    }

    return true;
}

// Queues one frame and tries to send it. Returns false when the engine was closed.
static bool engine_send(ENGINE_CHANNEL_ENGINE *e, const ENGINE_CHANNEL_FRAME *frame) {
    size_t len = 0;
    char *bin = engine_channel_frame_encode(frame, &len);
    if (!bin) {
        engine_close(e, "cannot encode a frame");
        return false;
    }

    if (e->out.sent) {
        memmove(e->out.data, &e->out.data[e->out.sent], e->out.len - e->out.sent);
        e->out.len -= e->out.sent;
        e->out.sent = 0;
    }

    // an engine that does not read gets a fresh start instead of unbounded memory
    if (e->out.len + len > ENGINE_CHANNEL_MAX_UNSENT) {
        freez(bin);
        engine_close(e, "the engine is not reading");
        return false;
    }

    if (e->out.len + len > e->out.size) {
        e->out.size = e->out.len + len;
        e->out.data = reallocz(e->out.data, e->out.size);
    }

    memcpy(&e->out.data[e->out.len], bin, len);
    e->out.len += len;
    freez(bin);

    return engine_flush(e);
}

static bool engine_refuse(ENGINE_CHANNEL_ENGINE *e, uint64_t id, ENGINE_CHANNEL_REFUSED_REASON reason, const char *why) {
    nd_log(NDLS_DAEMON, NDLP_INFO,
           "ENGINE CHANNEL: refused engine '%s' (pid %d): %s",
           e->name, (int)e->pid, why);

    ENGINE_CHANNEL_FRAME frame = {
        .id = id,
        .body = ENGINE_CHANNEL_BODY_REFUSED,
        .refused = {
            .reason = reason,
            .version_min = ENGINE_CHANNEL_VERSION,
            .version_max = ENGINE_CHANNEL_VERSION,
        },
    };

    e->closing = true;
    return engine_send(e, &frame);
}

static bool links_taken(void) {
    for (ENGINE_CHANNEL_ENGINE *e = ec.engines; e; e = e->next) {
        if (e->attached && e->accepts_links)
            return true;
    }

    return false;
}

static bool engine_hello(ENGINE_CHANNEL_ENGINE *e, const ENGINE_CHANNEL_FRAME *frame) {
    const ENGINE_CHANNEL_HELLO *hello = &frame->hello;

    // the name only reaches the logs
    strncpyz(e->name, hello->name, ENGINE_CHANNEL_NAME_MAX);
    for (char *s = e->name; *s; s++) {
        if ((unsigned char)*s < 0x20 || (unsigned char)*s >= 0x7f)
            *s = '_';
    }

    if (hello->version_min > ENGINE_CHANNEL_VERSION || hello->version_max < ENGINE_CHANNEL_VERSION)
        return engine_refuse(e, frame->id, ENGINE_CHANNEL_REFUSED_VERSION, "no common channel version");

    if (ec.attached >= ENGINE_CHANNEL_MAX_ENGINES)
        return engine_refuse(e, frame->id, ENGINE_CHANNEL_REFUSED_TOO_MANY_ENGINES, "too many engines");

    if (hello->accepts_links && links_taken())
        return engine_refuse(e, frame->id, ENGINE_CHANNEL_REFUSED_LINKS_TAKEN, "another engine has the link connections");

    e->attached = true;
    e->accepts_links = hello->accepts_links;
    ec.attached++;

    nd_log(NDLS_DAEMON, NDLP_INFO,
           "ENGINE CHANNEL: engine '%s' (pid %d) attached%s",
           e->name, (int)e->pid, e->accepts_links ? ", accepting link connections" : "");

    ENGINE_CHANNEL_FRAME welcome = {
        .id = frame->id,
        .body = ENGINE_CHANNEL_BODY_WELCOME,
        .welcome = {
            .version = ENGINE_CHANNEL_VERSION,
            .machine_guid = machine_guid_get_txt(),
            .hostname = netdata_configured_hostname,
            .agent_version = NETDATA_VERSION,
        },
    };

    return engine_send(e, &welcome);
}

// Returns false when the engine was closed.
static bool engine_frame(ENGINE_CHANNEL_ENGINE *e, const char *data, size_t len) {
    ENGINE_CHANNEL_FRAME frame;
    if (!engine_channel_frame_decode(data, len, &frame)) {
        engine_protocol_error(e, "a frame does not decode");
        return false;
    }

    if (!e->attached) {
        if (frame.body != ENGINE_CHANNEL_BODY_HELLO) {
            engine_protocol_error(e, "the first frame is not a hello");
            return false;
        }

        return engine_hello(e, &frame);
    }

    if (frame.body == ENGINE_CHANNEL_BODY_NONE && frame.id != 0) {
        ENGINE_CHANNEL_FRAME reply = {
            .id = frame.id,
            .body = ENGINE_CHANNEL_BODY_UNSUPPORTED,
        };

        return engine_send(e, &reply);
    }

    engine_protocol_error(e, "a frame the agent does not expect from an engine");
    return false;
}

static void engine_read(ENGINE_CHANNEL_ENGINE *e) {
    if (e->in.size - e->in.len < ENGINE_CHANNEL_READ_CHUNK) {
        e->in.size = e->in.len + ENGINE_CHANNEL_READ_CHUNK;
        e->in.data = reallocz(e->in.data, e->in.size);
    }

    ssize_t rc = recv(e->fd, &e->in.data[e->in.len], e->in.size - e->in.len, 0);
    if (rc < 0) {
        if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)
            return;

        engine_close(e, "read failed");
        return;
    }

    if (rc == 0) {
        engine_close(e, "the engine closed the connection");
        return;
    }

    e->in.len += (size_t)rc;

    size_t pos = 0;
    while (e->in.len - pos >= 4) {
        const unsigned char *p = (const unsigned char *)&e->in.data[pos];
        size_t flen = ((size_t)p[0] << 24) | ((size_t)p[1] << 16) | ((size_t)p[2] << 8) | (size_t)p[3];

        if (flen > ENGINE_CHANNEL_MAX_FRAME) {
            engine_protocol_error(e, "a frame is larger than 1 MiB");
            return;
        }

        if (e->in.len - pos - 4 < flen)
            break;

        if (!engine_frame(e, &e->in.data[pos + 4], flen))
            return;

        pos += 4 + flen;

        // nothing after a Refused is read
        if (e->closing) {
            e->in.len = 0;
            return;
        }
    }

    if (pos) {
        memmove(e->in.data, &e->in.data[pos], e->in.len - pos);
        e->in.len -= pos;
    }

    // keep idle engines small once a large frame is gone
    if (!e->in.len && e->in.size > ENGINE_CHANNEL_READ_CHUNK) {
        freez(e->in.data);
        e->in.data = NULL;
        e->in.size = 0;
    }
}

static void engine_accept(void) {
    while (true) {
        int fd = accept4(ec.listen_fd, NULL, NULL, DEFAULT_SOCKET_FLAGS);
        if (fd < 0) {
            if (errno == EINTR)
                continue;

            if (errno != EAGAIN && errno != EWOULDBLOCK) {
                nd_log_limit_static_global_var(erl, 10, 0);
                nd_log_limit(&erl, NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: accept() failed");
            }
            return;
        }

        uid_t uid = (uid_t)-1;
        pid_t pid = 0;
        if (!sock_peer_credentials(fd, &uid, &pid) || uid != ec.euid) {
            nd_log_limit_static_global_var(erl, 10, 0);
            nd_log_limit(&erl, NDLS_DAEMON, NDLP_WARNING,
                         "ENGINE CHANNEL: refused a connection from another user (pid %d)", (int)pid);
            close(fd);
            continue;
        }

        if (sock_setnonblock(fd, true) != 1 || (DEFAULT_SOCKET_FLAGS == 0 && sock_setcloexec(fd, true) != 1)) {
            close(fd);
            continue;
        }

        ENGINE_CHANNEL_ENGINE *e = callocz(1, sizeof(*e));
        e->fd = fd;
        e->pid = pid;
        e->events = ND_POLL_READ;

        if (!nd_poll_add(ec.ndpl, fd, e->events, e)) {
            close(fd);
            freez(e);
            continue;
        }

        DOUBLE_LINKED_LIST_APPEND_ITEM_UNSAFE(ec.engines, e, prev, next);
    }
}

// --------------------------------------------------------------------------------------------------------------------
// the listener

// The run directory may be shared with other users (or be /tmp), so the socket
// lives in a directory only the agent's user can enter.
static bool engine_channel_private_dir(const char *dir) {
    if (mkdir(dir, 0700) != 0 && errno != EEXIST) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot create directory '%s'", dir);
        return false;
    }

    struct stat st;
    if (lstat(dir, &st) != 0) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot stat directory '%s'", dir);
        return false;
    }

    if (!S_ISDIR(st.st_mode) || st.st_uid != ec.euid || (st.st_mode & 077)) {
        nd_log(NDLS_DAEMON, NDLP_ERR,
               "ENGINE CHANNEL: '%s' must be a directory (not a symlink) owned by uid %u with mode 0700; "
               "not starting the channel",
               dir, (unsigned)ec.euid);
        return false;
    }

    return true;
}

static bool engine_channel_listen(void) {
    const char *run_dir = os_run_dir(true);
    if (!run_dir || !*run_dir) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: no run directory; not starting the channel");
        return false;
    }

    char dir[FILENAME_MAX + 1];
    snprintf(dir, sizeof(dir), "%s/" ENGINE_CHANNEL_DIR, run_dir);

    char path[FILENAME_MAX + 1];
    int len = snprintf(path, sizeof(path), "%s/" ENGINE_CHANNEL_SOCKET, dir);
    if (len < 0 || (size_t)len >= sizeof(ec.path)) {
        nd_log(NDLS_DAEMON, NDLP_ERR,
               "ENGINE CHANNEL: socket path '%s/" ENGINE_CHANNEL_SOCKET "' is longer than %zu bytes; "
               "not starting the channel",
               dir, sizeof(ec.path) - 1);
        return false;
    }

    if (!engine_channel_private_dir(dir))
        return false;

    int fd = socket(AF_UNIX, SOCK_STREAM | DEFAULT_SOCKET_FLAGS, 0);
    if (fd < 0) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot create a UNIX socket");
        return false;
    }

    if (sock_setnonblock(fd, true) != 1 || (DEFAULT_SOCKET_FLAGS == 0 && sock_setcloexec(fd, true) != 1)) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot set the socket flags");
        close(fd);
        return false;
    }

    // a socket left behind by an earlier run
    if (unlink(path) != 0 && errno != ENOENT) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot remove the stale socket '%s'", path);
        close(fd);
        return false;
    }

    struct sockaddr_un sun = { .sun_family = AF_UNIX };
    strncpyz(sun.sun_path, path, sizeof(sun.sun_path) - 1);

    if (bind(fd, (struct sockaddr *)&sun, sizeof(sun)) != 0) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot bind '%s'", path);
        close(fd);
        return false;
    }

    strncpyz(ec.path, path, sizeof(ec.path) - 1);

    if (listen(fd, 16) != 0) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot listen on '%s'", path);
        close(fd);
        return false;
    }

    ec.listen_fd = fd;
    return true;
}

// --------------------------------------------------------------------------------------------------------------------
// the thread

// Runs on the thread that stops this one. It writes one byte to the wake-up pipe.
static void engine_channel_canceller(void *data __maybe_unused) {
    if (ec.pipe[PIPE_WRITE] != -1 && write(ec.pipe[PIPE_WRITE], " ", 1) != 1) {
        // a full pipe already wakes the thread; nothing else can be done here
    }
}

static void engine_channel_drain_pipe(void) {
    char buf[64];
    while (read(ec.pipe[PIPE_READ], buf, sizeof(buf)) > 0)
        ;
}

static bool engine_channel_setup(void) {
    ec.euid = geteuid();

    ec.ndpl = nd_poll_create();
    if (!ec.ndpl) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot create the poll set");
        return false;
    }

    if (pipe(ec.pipe) != 0) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot create the wake-up pipe");
        ec.pipe[PIPE_READ] = ec.pipe[PIPE_WRITE] = -1;
        return false;
    }

    for (int i = 0; i < 2; i++) {
        sock_setnonblock(ec.pipe[i], true);
        sock_setcloexec(ec.pipe[i], true);
    }

    if (!nd_poll_add(ec.ndpl, ec.pipe[PIPE_READ], ND_POLL_READ, &pipe_marker)) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot poll the wake-up pipe");
        return false;
    }

    if (!engine_channel_listen())
        return false;

    if (!nd_poll_add(ec.ndpl, ec.listen_fd, ND_POLL_READ, &listener_marker)) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot poll the listening socket");
        return false;
    }

    return true;
}

static void engine_channel_cleanup(void) {
    while (ec.engines)
        engine_close(ec.engines, "the agent is stopping");

    if (ec.listen_fd != -1) {
        nd_poll_del(ec.ndpl, ec.listen_fd);
        close(ec.listen_fd);
        ec.listen_fd = -1;
    }

    if (ec.path[0]) {
        unlink(ec.path);
        ec.path[0] = '\0';
    }

    for (int i = 0; i < 2; i++) {
        if (ec.pipe[i] != -1) {
            if (ec.ndpl && i == PIPE_READ)
                nd_poll_del(ec.ndpl, ec.pipe[i]);
            close(ec.pipe[i]);
            ec.pipe[i] = -1;
        }
    }

    nd_poll_destroy(ec.ndpl);
    ec.ndpl = NULL;
}

void engine_channel_main(void *ptr) {
    struct netdata_static_thread *static_thread = ptr;

    worker_register("ENGINECHAN");
    worker_register_job_name(WORKER_JOB_ACCEPT, "accept");
    worker_register_job_name(WORKER_JOB_READ, "read");
    worker_register_job_name(WORKER_JOB_WRITE, "write");
    worker_register_job_name(WORKER_JOB_WAKE, "wake");

    if (engine_channel_setup()) {
        nd_thread_register_canceller(engine_channel_canceller, NULL);
        nd_log(NDLS_DAEMON, NDLP_INFO, "ENGINE CHANNEL: engines attach at '%s'", ec.path);

        while (!nd_thread_signaled_to_cancel()) {
            worker_is_idle();

            nd_poll_result_t ev;
            int rc = nd_poll_wait(ec.ndpl, -1, &ev);
            if (rc < 0) {
                nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: poll failed; stopping the channel");
                break;
            }

            if (rc == 0)
                continue;

            if (ev.data == &pipe_marker) {
                worker_is_busy(WORKER_JOB_WAKE);
                engine_channel_drain_pipe();
            }
            else if (ev.data == &listener_marker) {
                worker_is_busy(WORKER_JOB_ACCEPT);
                engine_accept();
            }
            else {
                ENGINE_CHANNEL_ENGINE *e = (ENGINE_CHANNEL_ENGINE *)ev.data;

                if (ev.events & ND_POLL_WRITE) {
                    worker_is_busy(WORKER_JOB_WRITE);
                    if (!engine_flush(e))
                        continue;
                }

                if (ev.events & (ND_POLL_READ | ND_POLL_HUP | ND_POLL_ERROR | ND_POLL_INVALID)) {
                    worker_is_busy(WORKER_JOB_READ);
                    if (e->closing)
                        engine_close(e, "refused");
                    else
                        engine_read(e);
                }
            }
        }

        // after this returns no canceller runs, so the pipe can be closed
        nd_thread_register_canceller(NULL, NULL);
    }

    engine_channel_cleanup();

    worker_unregister();
    static_thread->enabled = NETDATA_MAIN_THREAD_EXITED;
}
