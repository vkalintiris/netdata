// SPDX-License-Identifier: GPL-3.0-or-later

#include "spawn_server_internals.h"

#if defined(SPAWN_SERVER_MANAGER_CLIENT)

#define SPAWN_MANAGER_FD_ENV "NETDATA_MANAGER_FD"
#define SPAWN_MANAGER_PROGRAMS_ENV "NETDATA_MANAGER_PROGRAMS"
#define SPAWN_MANAGER_MAX_REQUEST (64 * 1024)
#define SPAWN_MANAGER_MAX_STATUS_LINE (64 * 1024)

// How often a waiting start checks whether its thread must stop.
#define SPAWN_MANAGER_CANCEL_CHECK_MS 100

// How long a start may take, from sending the request to the answer.
usec_t spawn_manager_start_timeout_ut = 10 * USEC_PER_SEC;

typedef enum {
    MANAGER_STATUS_INVALID = 0,
    MANAGER_STATUS_STARTED,
    MANAGER_STATUS_REFUSED,
    MANAGER_STATUS_EXITED,
} MANAGER_STATUS;

struct spawn_manager_status {
    char *data;                 // bytes received and not parsed yet
    size_t len, size;
    SPAWN_MANAGER_STATE state;
    int wait_status;            // valid when state is SPAWN_MANAGER_EXITED
};

static struct {
    bool initialized;
    int fd;
    char *programs;             // space separated file names
    size_t request_id;
} manager = { .fd = -1 };

// --------------------------------------------------------------------------------------------------------------------
// the inherited channel

static int spawn_manager_inherited_fd(const char *value) {
    char *end = NULL;
    errno_clear();
    long fd = strtol(value, &end, 10);
    if(errno || end == value || *end || fd <= STDERR_FILENO || fd > INT_MAX)
        return -1;

    // The number may be stale and name a descriptor of ours, which must not be taken over.
    int domain = 0, type = 0;
    socklen_t domain_len = sizeof(domain), type_len = sizeof(type);
    if(getsockopt((int)fd, SOL_SOCKET, SO_DOMAIN, &domain, &domain_len) != 0 || domain != AF_UNIX ||
       getsockopt((int)fd, SOL_SOCKET, SO_TYPE, &type, &type_len) != 0 || type != SOCK_SEQPACKET)
        return -1;

    if(fcntl((int)fd, F_SETFD, FD_CLOEXEC) != 0)
        return -1;

    return (int)fd;
}

int spawn_manager_init(void) {
    if(manager.initialized)
        return manager.fd;
    manager.initialized = true;

    const char *fd = getenv(SPAWN_MANAGER_FD_ENV);
    if(!fd)
        return -1;

    manager.fd = spawn_manager_inherited_fd(fd);
    if(manager.fd == -1)
        nd_log(NDLS_DAEMON, NDLP_ERR,
               "SPAWN MANAGER: " SPAWN_MANAGER_FD_ENV " does not name a channel to nd-manager. "
               "Plugins that need privileges will run without them.");
    else {
        const char *programs = getenv(SPAWN_MANAGER_PROGRAMS_ENV);
        manager.programs = strdupz(programs ? programs : "");

#if defined(PR_CAP_AMBIENT)
        // nd-manager can only grant ambient capabilities, which every program we execute would inherit.
        // Kernels before 4.3 answer EINVAL: they have none, so there is nothing to keep.
        if(prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0) != 0 && errno != EINVAL)
            nd_log(NDLS_DAEMON, NDLP_ERR, "SPAWN MANAGER: cannot keep the capabilities of this process from its children.");
#endif
    }

    unsetenv(SPAWN_MANAGER_FD_ENV);
    unsetenv(SPAWN_MANAGER_PROGRAMS_ENV);
    return manager.fd;
}

bool spawn_manager_offers(const char *program) {
    if(manager.fd == -1 || !program || !*program)
        return false;

    size_t len = strlen(program);
    for(const char *s = manager.programs; *s ;) {
        size_t word = strcspn(s, " ");
        if(word == len && memcmp(s, program, len) == 0)
            return true;
        s += word;
        s += strspn(s, " ");
    }
    return false;
}

// --------------------------------------------------------------------------------------------------------------------
// status lines

static void spawn_manager_status_free(struct spawn_manager_status *st) {
    if(!st) return;
    freez(st->data);
    freez(st);
}

void spawn_manager_instance_cleanup(SPAWN_INSTANCE *si) {
    spawn_manager_status_free(si->manager);
    si->manager = NULL;
}

static bool json_get_int(struct json_object *parent, const char *key, int64_t min, int *dst) {
    struct json_object *j;
    if(!json_object_is_type(parent, json_type_object) || !json_object_object_get_ex(parent, key, &j) ||
       !json_object_is_type(j, json_type_int))
        return false;

    int64_t value = json_object_get_int64(j);
    if(value < min || value > INT_MAX)
        return false;

    *dst = (int)value;
    return true;
}

// Parses {"started":{"pid":N}}, {"refused":{"reason":"..."}} or {"exited":{"wait_status":N}}.
// On MANAGER_STATUS_REFUSED *reason is allocated.
static MANAGER_STATUS spawn_manager_parse_status(const char *line, size_t len, int *value, char **reason) {
    if(memchr(line, '\0', len))
        return MANAGER_STATUS_INVALID;

    struct json_tokener *tok = json_tokener_new();
    if(!tok)
        return MANAGER_STATUS_INVALID;
    json_tokener_set_flags(tok, JSON_TOKENER_STRICT);
    // the terminating NUL is part of the input: it completes the value
    CLEAN_JSON_OBJECT *root = json_tokener_parse_ex(tok, line, (int)len + 1);
    bool parsed = json_tokener_get_error(tok) == json_tokener_success;
    json_tokener_free(tok);

    if(!parsed || !json_object_is_type(root, json_type_object) || json_object_object_length(root) != 1)
        return MANAGER_STATUS_INVALID;

    struct json_object *body, *j;
    if(json_object_object_get_ex(root, "started", &body))
        return json_get_int(body, "pid", 1, value) ? MANAGER_STATUS_STARTED : MANAGER_STATUS_INVALID;

    if(json_object_object_get_ex(root, "exited", &body))
        return json_get_int(body, "wait_status", 0, value) && (WIFEXITED(*value) || WIFSIGNALED(*value)) ?
                   MANAGER_STATUS_EXITED : MANAGER_STATUS_INVALID;

    if(json_object_object_get_ex(root, "refused", &body) && json_object_is_type(body, json_type_object) &&
       json_object_object_get_ex(body, "reason", &j) && json_object_is_type(j, json_type_string)) {
        *reason = strdupz(json_object_get_string(j));
        return MANAGER_STATUS_REFUSED;
    }

    return MANAGER_STATUS_INVALID;
}

typedef enum { LINE_NONE, LINE_READY, LINE_ERROR } LINE_RESULT;

// Reads what is available, without blocking. On LINE_READY the line, without its newline, is st->data
// up to *line_len; the caller must release it with spawn_manager_consume_line().
// On LINE_ERROR *error explains why no more lines can come.
static LINE_RESULT spawn_manager_next_line(int sock, struct spawn_manager_status *st, size_t *line_len, const char **error) {
    for(;;) {
        char *newline = st->len ? memchr(st->data, '\n', st->len) : NULL;
        if(newline) {
            *newline = '\0';
            *line_len = newline - st->data;
            return LINE_READY;
        }

        if(st->len >= SPAWN_MANAGER_MAX_STATUS_LINE) {
            *error = "it sent a status that is too long";
            return LINE_ERROR;
        }

        if(st->size - st->len < 256) {
            st->size = st->size ? st->size * 2 : 512;
            st->data = reallocz(st->data, st->size);
        }

        ssize_t bytes = recv(sock, st->data + st->len, st->size - st->len, MSG_DONTWAIT);
        if(bytes > 0) {
            st->len += (size_t)bytes;
            continue;
        }
        if(bytes < 0 && errno == EINTR)
            continue;
        if(bytes < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
            return LINE_NONE;

        *error = st->len ? "it closed the connection in the middle of a status" : "it closed the connection";
        return LINE_ERROR;
    }
}

static void spawn_manager_consume_line(struct spawn_manager_status *st, size_t line_len) {
    st->len -= line_len + 1;
    memmove(st->data, st->data + line_len + 1, st->len);
}

SPAWN_MANAGER_STATE spawn_manager_receive(SPAWN_INSTANCE *si) {
    struct spawn_manager_status *st = si->manager;
    if(st->state != SPAWN_MANAGER_RUNNING)
        return st->state;

    size_t len = 0;
    const char *error = NULL;
    switch(spawn_manager_next_line(si->sock, st, &len, &error)) {
        case LINE_NONE:
            return SPAWN_MANAGER_RUNNING;

        case LINE_READY: {
            char *reason = NULL;
            int value = -1;
            if(spawn_manager_parse_status(st->data, len, &value, &reason) == MANAGER_STATUS_EXITED) {
                st->wait_status = value;
                st->state = SPAWN_MANAGER_EXITED;

                // Report what the spawn server reports for its own children.
                if(WIFEXITED(value) && WEXITSTATUS(value))
                    nd_log(NDLS_COLLECTORS, NDLP_WARNING,
                           "SPAWN MANAGER: '%s' (pid %d, request %zu) exited with exit code %d",
                           si->cmdline, si->child_pid, si->request_id, WEXITSTATUS(value));
                else if(WIFSIGNALED(value))
                    nd_log(NDLS_COLLECTORS,
                           WTERMSIG(value) == SIGPIPE || WTERMSIG(value) == SIGTERM ? NDLP_DEBUG : NDLP_WARNING,
                           "SPAWN MANAGER: '%s' (pid %d, request %zu) %s signal %d",
                           si->cmdline, si->child_pid, si->request_id,
                           WCOREDUMP(value) ? "coredump'd due to" : "killed by", WTERMSIG(value));
                return st->state;
            }
            freez(reason);
            error = "it sent an invalid status";
            break;
        }

        case LINE_ERROR:
            break;
    }

    st->state = SPAWN_MANAGER_FAILED;
    nd_log(NDLS_COLLECTORS, NDLP_ERR,
           "SPAWN MANAGER: lost track of '%s' (pid %d, request %zu), nd-manager will not report its exit: %s",
           si->cmdline, si->child_pid, si->request_id, error);
    return st->state;
}

int spawn_manager_wait_status(SPAWN_INSTANCE *si, bool block) {
    SPAWN_MANAGER_STATE state;
    while((state = spawn_manager_receive(si)) == SPAWN_MANAGER_RUNNING && block) {
        struct pollfd pfd = { .fd = si->sock, .events = POLLIN };
        if(poll(&pfd, 1, -1) < 0 && errno != EINTR && errno != EAGAIN)
            break;
    }
    return state == SPAWN_MANAGER_EXITED ? si->manager->wait_status : -1;
}

// --------------------------------------------------------------------------------------------------------------------
// starting programs

// JSON carries only valid UTF-8, and nd-manager rejects the whole request otherwise.
static bool is_valid_utf8(const char *txt) {
    const uint8_t *s = (const uint8_t *)txt;
    while(*s) {
        size_t more;
        uint32_t c = *s++, min;
        if(c < 0x80) continue;
        else if((c & 0xE0) == 0xC0) { more = 1; c &= 0x1F; min = 0x80; }
        else if((c & 0xF0) == 0xE0) { more = 2; c &= 0x0F; min = 0x800; }
        else if((c & 0xF8) == 0xF0) { more = 3; c &= 0x07; min = 0x10000; }
        else return false;

        while(more--) {
            if((*s & 0xC0) != 0x80) return false;
            c = (c << 6) | (*s++ & 0x3F);
        }
        if(c < min || c > 0x10FFFF || (c >= 0xD800 && c <= 0xDFFF)) return false;
    }
    return true;
}

// nd-manager passes on only the variables its policy allows for the program.
static void spawn_manager_add_environment(BUFFER *wb) {
    buffer_json_member_add_object(wb, "env");
    for(char **e = environ; e && *e ; e++) {
        if(strncmp(*e, "NETDATA_", 8) != 0)
            continue;

        const char *value = strchr(*e, '=');
        if(!value)
            continue;

        CLEAN_CHAR_P *name = strndupz(*e, value - *e);
        value++;
        if(strcmp(name, SPAWN_MANAGER_FD_ENV) == 0 || strcmp(name, SPAWN_MANAGER_PROGRAMS_ENV) == 0 ||
           getenv(name) != value /* a duplicate getenv() does not see */)
            continue;

        if(!is_valid_utf8(name) || !is_valid_utf8(value)) {
            nd_log(NDLS_COLLECTORS, NDLP_WARNING,
                   "SPAWN MANAGER: not passing the environment variable '%s' to nd-manager, because it is not valid UTF-8",
                   is_valid_utf8(name) ? name : "[invalid name]");
            continue;
        }
        buffer_json_member_add_string(wb, name, value);
    }
    buffer_json_object_close(wb);
}

static bool spawn_manager_send(const char *data, size_t size, const int fds[SPAWN_SERVER_TRANSFER_FDS], usec_t deadline_ut) {
    struct iovec iov = { .iov_base = (void *)data, .iov_len = size };
    char control[CMSG_SPACE(sizeof(int) * SPAWN_SERVER_TRANSFER_FDS)] __attribute__((aligned(sizeof(size_t)))) = { 0 };
    struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1, .msg_control = control, .msg_controllen = sizeof(control) };
    struct cmsghdr *cmsg = CMSG_FIRSTHDR(&msg);
    cmsg->cmsg_level = SOL_SOCKET;
    cmsg->cmsg_type = SCM_RIGHTS;
    cmsg->cmsg_len = CMSG_LEN(sizeof(int) * SPAWN_SERVER_TRANSFER_FDS);
    memcpy(CMSG_DATA(cmsg), fds, sizeof(int) * SPAWN_SERVER_TRANSFER_FDS);

    // Each sendmsg() is one whole packet, so concurrent callers need no lock.
    for(;;) {
        if(sendmsg(manager.fd, &msg, MSG_NOSIGNAL | MSG_DONTWAIT) >= 0)
            return true;
        if(errno == EINTR)
            continue;

        bool queue_full = errno == EAGAIN || errno == EWOULDBLOCK;
        // the kernel is out of buffers, or too many descriptors are in transit
        bool no_resources = errno == ENOBUFS || errno == ETOOMANYREFS;
        if(!queue_full && !no_resources)
            return false;

        if(nd_thread_signaled_to_cancel()) {
            errno = ECANCELED;
            return false;
        }
        if(now_monotonic_usec() >= deadline_ut) {
            errno = ETIMEDOUT;
            return false;
        }
        if(no_resources)
            sleep_usec(10 * USEC_PER_MS);
        else {
            struct pollfd pfd = { .fd = manager.fd, .events = POLLOUT };
            if(poll(&pfd, 1, SPAWN_MANAGER_CANCEL_CHECK_MS) < 0 && errno != EINTR)
                return false;
        }
    }
}

// Waits for the answer to a start request. Returns the pid, or -1 after logging why there is none.
static pid_t spawn_manager_wait_started(SPAWN_INSTANCE *si, usec_t deadline_ut) {
    const char *error = NULL;
    size_t len = 0;
    LINE_RESULT rc;
    while((rc = spawn_manager_next_line(si->sock, si->manager, &len, &error)) == LINE_NONE) {
        usec_t now = now_monotonic_usec();
        if(now >= deadline_ut) {
            error = "it did not answer in time";
            break;
        }
        if(nd_thread_signaled_to_cancel()) {
            error = "this thread is stopping";
            break;
        }
        struct pollfd pfd = { .fd = si->sock, .events = POLLIN };
        int left_ms = (int)((deadline_ut - now + USEC_PER_MS - 1) / USEC_PER_MS);
        if(poll(&pfd, 1, MIN(left_ms, SPAWN_MANAGER_CANCEL_CHECK_MS)) < 0 && errno != EINTR) {
            error = "cannot wait for its answer";
            break;
        }
    }

    if(rc == LINE_READY) {
        int value = -1;
        CLEAN_CHAR_P *reason = NULL;
        MANAGER_STATUS status = spawn_manager_parse_status(si->manager->data, len, &value, &reason);
        spawn_manager_consume_line(si->manager, len);
        if(status == MANAGER_STATUS_STARTED)
            return value;

        if(status == MANAGER_STATUS_REFUSED) {
            errno_clear();
            nd_log(NDLS_COLLECTORS, NDLP_ERR, "SPAWN MANAGER: nd-manager refused to start '%s': %s", si->cmdline, reason);
            return -1;
        }
        error = "it sent an invalid status";
    }

    errno_clear();
    nd_log(NDLS_COLLECTORS, NDLP_ERR, "SPAWN MANAGER: nd-manager did not start '%s': %s", si->cmdline, error);
    return -1;
}

SPAWN_INSTANCE *spawn_manager_exec(const char *program, const char **args, int stderr_fd) {
    if(manager.fd == -1) {
        errno = ENOTCONN;
        return NULL;
    }

    for(size_t i = 0; args[i] ;i++) {
        if(!is_valid_utf8(args[i])) {
            nd_log(NDLS_COLLECTORS, NDLP_ERR,
                   "SPAWN MANAGER: cannot start '%s': argument %zu is not valid UTF-8", program, i + 1);
            return NULL;
        }
    }

    CLEAN_BUFFER *wb = buffer_create(0, NULL);
    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_MINIFY);
    buffer_json_member_add_string(wb, "program", program);
    buffer_json_member_add_array(wb, "args");
    for(size_t i = 0; args[i] ;i++)
        buffer_json_add_array_item_string(wb, args[i]);
    buffer_json_array_close(wb);
    spawn_manager_add_environment(wb);
    buffer_json_finalize(wb);

    if(buffer_strlen(wb) > SPAWN_MANAGER_MAX_REQUEST) {
        nd_log(NDLS_COLLECTORS, NDLP_ERR,
               "SPAWN MANAGER: cannot start '%s': its arguments and the NETDATA_* environment variables need %zu bytes, "
               "but nd-manager accepts up to %d", program, buffer_strlen(wb), SPAWN_MANAGER_MAX_REQUEST);
        return NULL;
    }

    SPAWN_INSTANCE *si = callocz(1, sizeof(*si));
    si->request_id = __atomic_add_fetch(&manager.request_id, 1, __ATOMIC_RELAXED);
    si->sock = si->read_fd = si->write_fd = -1;
    si->manager = callocz(1, sizeof(*si->manager));
    si->cmdline = strdupz(program); // it is logged, and the arguments may carry secrets

    int in[2] = { -1, -1 }, out[2] = { -1, -1 }, status[2] = { -1, -1 };
    bool sent = false;
    usec_t deadline_ut = now_monotonic_usec() + spawn_manager_start_timeout_ut;
    if(pipe2(in, O_CLOEXEC) == 0 && pipe2(out, O_CLOEXEC) == 0 &&
       socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, status) == 0) {
        const int fds[SPAWN_SERVER_TRANSFER_FDS] = { in[0], out[1], stderr_fd, status[1] };
        sent = spawn_manager_send(buffer_tostring(wb), buffer_strlen(wb), fds, deadline_ut);
    }
    if(!sent)
        nd_log(NDLS_COLLECTORS, NDLP_ERR, "SPAWN MANAGER: cannot ask nd-manager to start '%s'", program);

    if(in[0] != -1) close(in[0]);
    if(out[1] != -1) close(out[1]);
    if(status[1] != -1) close(status[1]);
    si->write_fd = in[1];
    si->read_fd = out[0];
    si->sock = status[0];

    pid_t pid = sent ? spawn_manager_wait_started(si, deadline_ut) : -1;
    if(pid == -1) {
        // Closing the status socket also stops a program that nd-manager starts after we gave up.
        spawn_server_exec_destroy(si);
        return NULL;
    }

    si->child_pid = pid;
    nd_log(NDLS_COLLECTORS, NDLP_DEBUG, "SPAWN MANAGER: '%s' started with pid %d", program, pid);
    return si;
}

#endif
