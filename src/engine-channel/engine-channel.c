// SPDX-License-Identifier: GPL-3.0-or-later

#include "engine-channel.h"
#include "engine-channel-proto.h"
#include "daemon/machine-guid.h"
#include "streaming/stream.h"

#define ENGINE_CHANNEL_VERSION 1
#define ENGINE_CHANNEL_MAX_ENGINES 8
#define ENGINE_CHANNEL_MAX_FRAME (1024 * 1024)
#define ENGINE_CHANNEL_MAX_UNSENT (4 * 1024 * 1024)
#define ENGINE_CHANNEL_READ_CHUNK (64 * 1024)
#define ENGINE_CHANNEL_MAX_WAITING 64
#define ENGINE_CHANNEL_DIR "engine"
#define ENGINE_CHANNEL_SOCKET "channel.sock"
#define ENGINE_CHANNEL_NODES_PER_FRAME 128

#define WORKER_JOB_ACCEPT 0
#define WORKER_JOB_READ 1
#define WORKER_JOB_WRITE 2
#define WORKER_JOB_WAKE 3
#define WORKER_JOB_PASS 4
#define WORKER_JOB_PARENTS 5
#define WORKER_JOB_REQUEST 6
#define WORKER_JOB_NODES 7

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

    // the first bytes of out, up to the end of the whole set of hosts sent on
    // attach; they do not count toward ENGINE_CHANNEL_MAX_UNSENT
    size_t set_end;

    // non-zero while this engine has the link connections; see ecw.links_id
    uint64_t links_id;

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

    // descriptors waiting in out, oldest first; each goes with the first byte
    // of the frame that starts at its offset in out.data
    struct {
        struct {
            int fd;
            size_t offset;
        } *items;
        size_t len;
        size_t size;
    } fds;

    struct engine_channel_engine *prev, *next;
} ENGINE_CHANNEL_ENGINE;

// A connection handed over by a web server thread, waiting for the channel thread.
typedef struct engine_channel_passed {
    int fd;
    // the attachment it was accepted for; another attachment never receives it
    uint64_t links_id;
    bool tls_available;
    bool tls_required;
    char client_ip[INET6_ADDRSTRLEN];
    char client_port[NI_MAXSERV];
    struct engine_channel_passed *prev, *next;
} ENGINE_CHANNEL_PASSED;

// A host the agent receives by streaming, in the table streaming feeds.
typedef struct engine_channel_host {
    // the key in ecw.hosts.index
    ND_UUID host_id;
    ND_UUID via;
    bool via_known;

    // false: lost, kept until the thread has sent that
    bool present;

    // on ecw.hosts.changed
    bool changed;

    uint32_t hops;

    // the receiver connection of the gain; a loss must carry the same
    uint32_t connection;

    struct engine_channel_host *prev, *next;
    struct engine_channel_host *changed_prev, *changed_next;
} ENGINE_CHANNEL_HOST;

// What the thread copies out of the table, to encode without the mutex.
typedef struct {
    ND_UUID host_id;
    ND_UUID via;
    bool via_known;
    bool present;
    uint32_t hops;
} ENGINE_CHANNEL_HOST_STATE;

// The state other threads touch, always under the mutex. Everything else in this
// file belongs to the channel thread.
static struct {
    // uv_mutex_t is a pthread mutex where the channel is built; a static
    // initializer makes it usable before the thread starts and after it stops
    netdata_mutex_t mutex;

    // the thread takes work, and the wake-up pipe is open
    bool running;

    // the attachment of the engine with accepts_links; 0 when there is none
    uint64_t links_id;

    // connections in the queue, plus those an engine's output still holds
    size_t waiting;

    ENGINE_CHANNEL_PASSED *queue;

    // the latest Parents frame from streaming, encoded, not yet taken by the
    // thread; it may arrive before the thread starts
    struct {
        char *data;
        size_t len;
    } parents;

    // the hosts received now, fed by streaming; bounded by the hosts that have a
    // receiver, plus lost ones until the thread has sent the loss
    struct {
        // JudyHS: the 16 bytes of the host's machine GUID -> ENGINE_CHANNEL_HOST
        Pvoid_t index;
        ENGINE_CHANNEL_HOST *all;
        // changed since the thread last looked; only while it runs
        ENGINE_CHANNEL_HOST *changed;
    } hosts;
} ecw = {
    .mutex = PTHREAD_MUTEX_INITIALIZER,
};

static struct {
    nd_poll_t *ndpl;
    int listen_fd;
    int pipe[2];
    uid_t euid;
    size_t attached;
    uint64_t links_seq;
    char path[sizeof(((struct sockaddr_un *)NULL)->sun_path)];
    ENGINE_CHANNEL_ENGINE *engines;

    // the Parents frame last sent to the engines; every Welcome is followed by it
    struct {
        char *data;
        size_t len;
    } parents;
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

    // the engine went away before these were sent
    for (size_t i = 0; i < e->fds.len; i++)
        close(e->fds.items[i].fd);

    if (e->links_id) {
        netdata_mutex_lock(&ecw.mutex);
        if (ecw.links_id == e->links_id)
            ecw.links_id = 0;
        ecw.waiting -= e->fds.len;
        netdata_mutex_unlock(&ecw.mutex);
    }

    nd_poll_del(ec.ndpl, e->fd);
    close(e->fd);

    DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(ec.engines, e, prev, next);
    freez(e->in.data);
    freez(e->out.data);
    freez(e->fds.items);
    freez(e);
}

// Connections that left the channel's hands: sent, or closed.
static void engine_channel_waiting_done(size_t n) {
    netdata_mutex_lock(&ecw.mutex);
    ecw.waiting -= n;
    netdata_mutex_unlock(&ecw.mutex);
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
    size_t passed = 0;
    bool failed = false;

    while (e->out.sent < e->out.len) {
        // stop before the next frame that carries a descriptor, or send it with it
        size_t end = e->out.len;
        int fd = -1;
        if (e->fds.len) {
            if (e->fds.items[0].offset == e->out.sent) {
                fd = e->fds.items[0].fd;
                if (e->fds.len > 1)
                    end = e->fds.items[1].offset;
            }
            else
                end = e->fds.items[0].offset;
        }

        const char *data = &e->out.data[e->out.sent];
        size_t len = end - e->out.sent;
        ssize_t rc = (fd == -1) ? send(e->fd, data, len, ENGINE_CHANNEL_SEND_FLAGS)
                                : sock_send_with_fd(e->fd, data, len, fd, ENGINE_CHANNEL_SEND_FLAGS);
        if (rc < 0) {
            if (errno == EINTR)
                continue;

            if (errno != EAGAIN && errno != EWOULDBLOCK)
                failed = true;

            break;
        }

        if (rc == 0)
            break;

        if (fd != -1) {
            // the engine has its own copy now
            close(fd);
            e->fds.len--;
            memmove(&e->fds.items[0], &e->fds.items[1], e->fds.len * sizeof(e->fds.items[0]));
            passed++;
        }

        e->out.sent += (size_t)rc;
    }

    if (passed)
        engine_channel_waiting_done(passed);

    if (failed) {
        engine_close(e, "write failed");
        return false;
    }

    if (e->out.sent == e->out.len) {
        e->out.sent = e->out.len = 0;
        e->set_end = 0;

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

// Queues one encoded frame (NULL when encoding failed), with a descriptor to attach
// to its first byte unless fd is -1, and tries to send it. The descriptor belongs to
// the engine from here on: it is closed once sent, or when the engine is closed.
// A frame of the whole set of hosts (whole_set) does not count toward the unsent
// limit: the set is bounded by the table, and an engine must be able to attach to
// a parent of any size. Returns false when the engine was closed.
static bool engine_queue_fd(ENGINE_CHANNEL_ENGINE *e, const char *bin, size_t len, int fd, bool whole_set) {
    if (e->out.sent) {
        memmove(e->out.data, &e->out.data[e->out.sent], e->out.len - e->out.sent);
        e->out.len -= e->out.sent;
        for (size_t i = 0; i < e->fds.len; i++)
            e->fds.items[i].offset -= e->out.sent;
        e->set_end = (e->set_end > e->out.sent) ? e->set_end - e->out.sent : 0;
        e->out.sent = 0;
    }

    if (fd != -1) {
        if (e->fds.len == e->fds.size) {
            e->fds.size = e->fds.size ? e->fds.size * 2 : 8;
            e->fds.items = reallocz(e->fds.items, e->fds.size * sizeof(e->fds.items[0]));
        }

        e->fds.items[e->fds.len].fd = fd;
        e->fds.items[e->fds.len].offset = e->out.len;
        e->fds.len++;
    }

    if (!bin) {
        engine_close(e, "cannot encode a frame");
        return false;
    }

    // an engine that does not read gets a fresh start instead of unbounded memory
    if (!whole_set && e->out.len - e->set_end + len > ENGINE_CHANNEL_MAX_UNSENT) {
        engine_close(e, "the engine is not reading");
        return false;
    }

    if (e->out.len + len > e->out.size) {
        e->out.size = e->out.len + len;
        e->out.data = reallocz(e->out.data, e->out.size);
    }

    memcpy(&e->out.data[e->out.len], bin, len);
    e->out.len += len;

    if (whole_set)
        e->set_end = e->out.len;

    return engine_flush(e);
}

static bool engine_send_fd(ENGINE_CHANNEL_ENGINE *e, const ENGINE_CHANNEL_FRAME *frame, int fd) {
    size_t len = 0;
    char *bin = engine_channel_frame_encode(frame, &len);
    bool rc = engine_queue_fd(e, bin, len, fd, false);
    freez(bin);
    return rc;
}

static bool engine_send(ENGINE_CHANNEL_ENGINE *e, const ENGINE_CHANNEL_FRAME *frame) {
    return engine_send_fd(e, frame, -1);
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

static bool engine_channel_nodes_update(ENGINE_CHANNEL_ENGINE *attaching);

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

    if (e->accepts_links) {
        e->links_id = ++ec.links_seq;

        netdata_mutex_lock(&ecw.mutex);
        ecw.links_id = e->links_id;
        netdata_mutex_unlock(&ecw.mutex);
    }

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
            // as configured, whether or not the web server could load them: each
            // Connection says if TLS is available on it
            .certificate_path = netdata_ssl_security_cert,
            .key_path = netdata_ssl_security_key,
        },
    };

    if (!engine_send(e, &welcome))
        return false;

    if (!engine_queue_fd(e, ec.parents.data, ec.parents.len, -1, false))
        return false;

    return engine_channel_nodes_update(e);
}

// Answered on this thread by the rules of the STREAM request, which do not block.
static bool engine_validate_stream_key(ENGINE_CHANNEL_ENGINE *e, const ENGINE_CHANNEL_FRAME *frame) {
    const ENGINE_CHANNEL_VALIDATE_STREAM_KEY *v = &frame->validate_stream_key;

    const char *why;
    STREAM_HANDSHAKE reason;
    if (v->malformed) {
        reason = STREAM_HANDSHAKE_PARENT_DENIED_ACCESS;
        why = "a field of the request holds a NUL byte";
    }
    else
        reason = stream_receiver_check_key(v->api_key, v->machine_guid, v->client_ip, &why);

    char text[256];
    if (reason != STREAM_HANDSHAKE_NEVER)
        snprintfz(text, sizeof(text) - 1, "%s (%s)", why, stream_handshake_error_to_string(reason));

    ENGINE_CHANNEL_FRAME reply = {
        .id = frame->id,
        .body = ENGINE_CHANNEL_BODY_STREAM_KEY_VERDICT,
        .stream_key_verdict = {
            .accepted = reason == STREAM_HANDSHAKE_NEVER,
            .reason = reason == STREAM_HANDSHAKE_NEVER ? NULL : text,
        },
    };

    return engine_send(e, &reply);
}

// Returns false when the engine was closed.
static bool engine_frame_decoded(ENGINE_CHANNEL_ENGINE *e, const ENGINE_CHANNEL_FRAME *frame) {
    if (!e->attached) {
        if (frame->body != ENGINE_CHANNEL_BODY_HELLO) {
            engine_protocol_error(e, "the first frame is not a hello");
            return false;
        }

        return engine_hello(e, frame);
    }

    if (frame->body == ENGINE_CHANNEL_BODY_VALIDATE_STREAM_KEY) {
        worker_is_busy(WORKER_JOB_REQUEST);
        return engine_validate_stream_key(e, frame);
    }

    if (frame->body == ENGINE_CHANNEL_BODY_NONE && frame->id != 0) {
        ENGINE_CHANNEL_FRAME reply = {
            .id = frame->id,
            .body = ENGINE_CHANNEL_BODY_UNSUPPORTED,
        };

        return engine_send(e, &reply);
    }

    engine_protocol_error(e, "a frame the agent does not expect from an engine");
    return false;
}

// Returns false when the engine was closed.
static bool engine_frame(ENGINE_CHANNEL_ENGINE *e, const char *data, size_t len) {
    ENGINE_CHANNEL_FRAME frame;
    if (!engine_channel_frame_decode(data, len, &frame)) {
        engine_protocol_error(e, "a frame does not decode");
        return false;
    }

    bool rc = engine_frame_decoded(e, &frame);
    engine_channel_frame_cleanup(&frame);
    return rc;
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
// link connections

// Sends the queued connections to the engine they were accepted for; a connection
// whose engine went away is closed.
static void engine_channel_pass_queued(void) {
    netdata_mutex_lock(&ecw.mutex);
    ENGINE_CHANNEL_PASSED *queue = ecw.queue;
    ecw.queue = NULL;
    netdata_mutex_unlock(&ecw.mutex);

    ENGINE_CHANNEL_ENGINE *links = NULL;
    for (ENGINE_CHANNEL_ENGINE *e = ec.engines; e; e = e->next) {
        if (e->links_id) {
            links = e;
            break;
        }
    }

    size_t closed = 0;
    while (queue) {
        ENGINE_CHANNEL_PASSED *p = queue;
        DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(queue, p, prev, next);

        if (links && links->links_id == p->links_id) {
            ENGINE_CHANNEL_FRAME frame = {
                .id = 0,
                .body = ENGINE_CHANNEL_BODY_CONNECTION,
                .connection = {
                    .client_ip = p->client_ip,
                    .client_port = p->client_port,
                    .tls_available = p->tls_available,
                    .tls_required = p->tls_required,
                },
            };

            if (!engine_send_fd(links, &frame, p->fd))
                links = NULL;
        }
        else {
            close(p->fd);
            closed++;
        }

        freez(p);
    }

    if (closed)
        engine_channel_waiting_done(closed);
}

static void engine_channel_hosts_forget_changes_unsafe(void);

// Closes what the queue holds once the thread no longer takes work.
static void engine_channel_stop_work(void) {
    netdata_mutex_lock(&ecw.mutex);
    ecw.running = false;
    ENGINE_CHANNEL_PASSED *queue = ecw.queue;
    ecw.queue = NULL;
    engine_channel_hosts_forget_changes_unsafe();
    netdata_mutex_unlock(&ecw.mutex);

    size_t closed = 0;
    while (queue) {
        ENGINE_CHANNEL_PASSED *p = queue;
        DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(queue, p, prev, next);
        close(p->fd);
        freez(p);
        closed++;
    }

    if (closed)
        engine_channel_waiting_done(closed);
}

ENGINE_CHANNEL_PASS engine_channel_pass_connection(
    int fd, const char *client_ip, const char *client_port, bool tls_available, bool tls_required)
{
    ENGINE_CHANNEL_PASSED *p = callocz(1, sizeof(*p));
    p->fd = fd;
    p->tls_available = tls_available;
    p->tls_required = tls_required;
    strncpyz(p->client_ip, client_ip ? client_ip : "", sizeof(p->client_ip) - 1);
    strncpyz(p->client_port, client_port ? client_port : "", sizeof(p->client_port) - 1);

    ENGINE_CHANNEL_PASS rc;

    netdata_mutex_lock(&ecw.mutex);

    if (!ecw.running || !ecw.links_id)
        rc = ENGINE_CHANNEL_PASS_NO_ENGINE;
    else if (ecw.waiting >= ENGINE_CHANNEL_MAX_WAITING)
        rc = ENGINE_CHANNEL_PASS_BUSY;
    else {
        p->links_id = ecw.links_id;

        bool wake = !ecw.queue;
        DOUBLE_LINKED_LIST_APPEND_ITEM_UNSAFE(ecw.queue, p, prev, next);
        ecw.waiting++;

        // under the mutex, because the thread closes the pipe only after it stops running
        if (wake && write(ec.pipe[PIPE_WRITE], "w", 1) != 1) {
            // a full pipe already wakes the thread
        }

        rc = ENGINE_CHANNEL_PASS_OK;
    }

    netdata_mutex_unlock(&ecw.mutex);

    if (rc != ENGINE_CHANNEL_PASS_OK)
        freez(p);

    return rc;
}

// --------------------------------------------------------------------------------------------------------------------
// parents

static char *engine_channel_parents_encode(const ENGINE_CHANNEL_PARENTS *parents, size_t *len) {
    ENGINE_CHANNEL_FRAME frame = {
        .id = 0,
        .body = ENGINE_CHANNEL_BODY_PARENTS,
        .parents = *parents,
    };

    return engine_channel_frame_encode(&frame, len);
}

// Sends the latest snapshot from streaming to every attached engine, unless it is
// the one they already have.
static void engine_channel_parents_update(void) {
    netdata_mutex_lock(&ecw.mutex);
    char *data = ecw.parents.data;
    size_t len = ecw.parents.len;
    ecw.parents.data = NULL;
    ecw.parents.len = 0;
    netdata_mutex_unlock(&ecw.mutex);

    if (!data)
        return;

    if (ec.parents.data && len == ec.parents.len && memcmp(data, ec.parents.data, len) == 0) {
        freez(data);
        return;
    }

    freez(ec.parents.data);
    ec.parents.data = data;
    ec.parents.len = len;

    ENGINE_CHANNEL_ENGINE *next;
    for (ENGINE_CHANNEL_ENGINE *e = ec.engines; e; e = next) {
        next = e->next;

        if (e->attached && !e->closing)
            engine_queue_fd(e, ec.parents.data, ec.parents.len, -1, false);
    }
}

void engine_channel_set_parents(const ENGINE_CHANNEL_PARENTS *parents) {
    // encoded here, so the mutex covers only a pointer swap and the wake-up
    size_t len = 0;
    char *data = engine_channel_parents_encode(parents, &len);
    if (!data) {
        nd_log_limit_static_global_var(erl, 10, 0);
        nd_log_limit(&erl, NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot encode the parents");
        return;
    }

    netdata_mutex_lock(&ecw.mutex);

    bool same = ecw.parents.data && ecw.parents.len == len && memcmp(ecw.parents.data, data, len) == 0;
    if (same)
        freez(data);
    else {
        freez(ecw.parents.data);
        ecw.parents.data = data;
        ecw.parents.len = len;

        // under the mutex, because the thread closes the pipe only after it stops running
        if (ecw.running && write(ec.pipe[PIPE_WRITE], "p", 1) != 1) {
            // a full pipe already wakes the thread
        }
    }

    netdata_mutex_unlock(&ecw.mutex);
}

// --------------------------------------------------------------------------------------------------------------------
// the hosts this agent receives

static void engine_channel_host_remove_unsafe(ENGINE_CHANNEL_HOST *h) {
    if (h->changed)
        DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(ecw.hosts.changed, h, changed_prev, changed_next);

    DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(ecw.hosts.all, h, prev, next);

    if (JudyHSDel(&ecw.hosts.index, (void *)h->host_id.uuid, sizeof(nd_uuid_t), PJE0) != 1)
        fatal("ENGINE CHANNEL: corrupted JudyHS array of hosts");

    freez(h);
}

// While the thread does not run no engine is attached: an attaching engine gets
// the whole set, so there is nothing to remember about changes, and a lost host
// can go at once.
static void engine_channel_host_changed_unsafe(ENGINE_CHANNEL_HOST *h) {
    if (!ecw.running) {
        if (!h->present)
            engine_channel_host_remove_unsafe(h);
        return;
    }

    if (h->changed)
        return;

    bool wake = !ecw.hosts.changed;
    DOUBLE_LINKED_LIST_APPEND_ITEM_UNSAFE(ecw.hosts.changed, h, changed_prev, changed_next);
    h->changed = true;

    // once per batch; under the mutex, because the thread closes the pipe only after it stops running
    if (wake && write(ec.pipe[PIPE_WRITE], "n", 1) != 1) {
        // a full pipe already wakes the thread
    }
}

// Called when the thread stops running.
static void engine_channel_hosts_forget_changes_unsafe(void) {
    while (ecw.hosts.changed) {
        ENGINE_CHANNEL_HOST *h = ecw.hosts.changed;
        DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(ecw.hosts.changed, h, changed_prev, changed_next);
        h->changed = false;

        if (!h->present)
            engine_channel_host_remove_unsafe(h);
    }
}

void engine_channel_node_gained(const ND_UUID *host_id, const ND_UUID *via, uint32_t hops, uint32_t connection) {
    netdata_mutex_lock(&ecw.mutex);

    Pvoid_t *PValue = JudyHSIns(&ecw.hosts.index, (void *)host_id->uuid, sizeof(nd_uuid_t), PJE0);
    if (!PValue || PValue == PJERR)
        fatal("ENGINE CHANNEL: corrupted JudyHS array of hosts");

    ENGINE_CHANNEL_HOST *h = *PValue;
    if (!h) {
        h = callocz(1, sizeof(*h));
        h->host_id = *host_id;
        *PValue = h;
        DOUBLE_LINKED_LIST_APPEND_ITEM_UNSAFE(ecw.hosts.all, h, prev, next);
    }

    h->present = true;
    h->via_known = via != NULL;
    h->via = via ? *via : UUID_ZERO;
    h->hops = hops;
    h->connection = connection;

    engine_channel_host_changed_unsafe(h);

    netdata_mutex_unlock(&ecw.mutex);
}

void engine_channel_node_lost(const ND_UUID *host_id, uint32_t connection) {
    netdata_mutex_lock(&ecw.mutex);

    Pvoid_t *PValue = JudyHSGet(ecw.hosts.index, (void *)host_id->uuid, sizeof(nd_uuid_t));
    ENGINE_CHANNEL_HOST *h = PValue ? *PValue : NULL;

    // a loss of another connection of the host is not this entry's
    if (h && h->present && h->connection == connection) {
        h->present = false;
        engine_channel_host_changed_unsafe(h);
    }

    netdata_mutex_unlock(&ecw.mutex);
}

static void engine_channel_host_state(ENGINE_CHANNEL_HOST_STATE *dst, const ENGINE_CHANNEL_HOST *h) {
    dst->host_id = h->host_id;
    dst->via = h->via;
    dst->via_known = h->via_known;
    dst->present = h->present;
    dst->hops = h->hops;
}

// Encodes states as Nodes frames of at most ENGINE_CHANNEL_NODES_PER_FRAME nodes.
// With whole_set, they go to `only`, the last frame (a single empty one when there
// are no states) is complete, and the result says whether `only` is still open.
// Otherwise every attached engine other than skip gets them, and the result is true.
static bool engine_channel_nodes_send(
    ENGINE_CHANNEL_ENGINE *only, ENGINE_CHANNEL_ENGINE *skip,
    const ENGINE_CHANNEL_HOST_STATE *states, size_t count, bool whole_set)
{
    ENGINE_CHANNEL_NODE nodes[ENGINE_CHANNEL_NODES_PER_FRAME];
    char guids[ENGINE_CHANNEL_NODES_PER_FRAME][UUID_STR_LEN];
    char vias[ENGINE_CHANNEL_NODES_PER_FRAME][UUID_STR_LEN];

    size_t pos = 0;
    do {
        size_t n = MIN(count - pos, (size_t)ENGINE_CHANNEL_NODES_PER_FRAME);

        for (size_t i = 0; i < n; i++) {
            const ENGINE_CHANNEL_HOST_STATE *st = &states[pos + i];

            uuid_unparse_lower(st->host_id.uuid, guids[i]);
            nodes[i] = (ENGINE_CHANNEL_NODE){
                .machine_guid = guids[i],
                .present = st->present,
                .hops = st->hops,
            };

            if (st->present && st->via_known) {
                uuid_unparse_lower(st->via.uuid, vias[i]);
                nodes[i].via = vias[i];
            }

            // a loss says only which host
            if (!st->present)
                nodes[i].hops = 0;
        }

        ENGINE_CHANNEL_FRAME frame = {
            .id = 0,
            .body = ENGINE_CHANNEL_BODY_NODES,
            .nodes = {
                .nodes = nodes,
                .count = n,
                .complete = whole_set && pos + n == count,
            },
        };

        size_t len = 0;
        char *bin = engine_channel_frame_encode(&frame, &len);

        if (whole_set) {
            if (!engine_queue_fd(only, bin, len, -1, true)) {
                freez(bin);
                return false;
            }
        }
        else {
            ENGINE_CHANNEL_ENGINE *next;
            for (ENGINE_CHANNEL_ENGINE *e = ec.engines; e; e = next) {
                next = e->next;

                if (e->attached && !e->closing && e != skip)
                    engine_queue_fd(e, bin, len, -1, false);
            }
        }

        freez(bin);
        pos += n;
    } while (pos < count);

    return true;
}

// Takes the changes since the thread last looked and, for an attaching engine,
// the whole set, in one hold of the mutex: every change after it reaches every
// engine, and none before it reaches the attaching engine as well as its set.
// Returns false when the attaching engine was closed.
static bool engine_channel_nodes_update(ENGINE_CHANNEL_ENGINE *attaching) {
    ENGINE_CHANNEL_HOST_STATE *changes = NULL;
    size_t changes_count = 0;

    ENGINE_CHANNEL_HOST_STATE *set = NULL;
    size_t set_count = 0;

    netdata_mutex_lock(&ecw.mutex);

    for (ENGINE_CHANNEL_HOST *h = ecw.hosts.changed; h; h = h->changed_next)
        changes_count++;

    if (changes_count) {
        changes = mallocz(changes_count * sizeof(*changes));

        size_t i = 0;
        while (ecw.hosts.changed) {
            ENGINE_CHANNEL_HOST *h = ecw.hosts.changed;
            DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(ecw.hosts.changed, h, changed_prev, changed_next);
            h->changed = false;

            engine_channel_host_state(&changes[i++], h);

            // its loss is sent below; nobody needs it after that
            if (!h->present)
                engine_channel_host_remove_unsafe(h);
        }
    }

    if (attaching) {
        for (ENGINE_CHANNEL_HOST *h = ecw.hosts.all; h; h = h->next) {
            if (h->present)
                set_count++;
        }

        if (set_count) {
            set = mallocz(set_count * sizeof(*set));

            size_t i = 0;
            for (ENGINE_CHANNEL_HOST *h = ecw.hosts.all; h; h = h->next) {
                if (h->present)
                    engine_channel_host_state(&set[i++], h);
            }
        }
    }

    netdata_mutex_unlock(&ecw.mutex);

    if (changes_count)
        engine_channel_nodes_send(NULL, attaching, changes, changes_count, false);

    bool alive = true;
    if (attaching)
        alive = engine_channel_nodes_send(attaching, NULL, set, set_count, true);

    freez(changes);
    freez(set);
    return alive;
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

    // until streaming says otherwise, the agent has no parents
    ENGINE_CHANNEL_PARENTS none = { 0 };
    ec.parents.data = engine_channel_parents_encode(&none, &ec.parents.len);
    if (!ec.parents.data) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ENGINE CHANNEL: cannot encode the parents");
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
    engine_channel_stop_work();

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

    freez(ec.parents.data);
    ec.parents.data = NULL;
    ec.parents.len = 0;
}

void engine_channel_main(void *ptr) {
    struct netdata_static_thread *static_thread = ptr;

    worker_register("ENGINECHAN");
    worker_register_job_name(WORKER_JOB_ACCEPT, "accept");
    worker_register_job_name(WORKER_JOB_READ, "read");
    worker_register_job_name(WORKER_JOB_WRITE, "write");
    worker_register_job_name(WORKER_JOB_WAKE, "wake");
    worker_register_job_name(WORKER_JOB_PASS, "pass");
    worker_register_job_name(WORKER_JOB_PARENTS, "parents");
    worker_register_job_name(WORKER_JOB_REQUEST, "request");
    worker_register_job_name(WORKER_JOB_NODES, "nodes");

    if (engine_channel_setup()) {
        nd_thread_register_canceller(engine_channel_canceller, NULL);
        nd_log(NDLS_DAEMON, NDLP_INFO, "ENGINE CHANNEL: engines attach at '%s'", ec.path);

        netdata_mutex_lock(&ecw.mutex);
        ecw.running = true;
        netdata_mutex_unlock(&ecw.mutex);

        // a snapshot handed over before the thread ran
        engine_channel_parents_update();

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
                // drained before the queue is taken, so a later hand-over always wakes the thread again
                engine_channel_drain_pipe();

                worker_is_busy(WORKER_JOB_PASS);
                engine_channel_pass_queued();

                worker_is_busy(WORKER_JOB_PARENTS);
                engine_channel_parents_update();

                worker_is_busy(WORKER_JOB_NODES);
                engine_channel_nodes_update(NULL);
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
