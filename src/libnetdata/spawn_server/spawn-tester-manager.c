// SPDX-License-Identifier: GPL-3.0-or-later

// Tests of the nd-manager client. Every case runs in a fresh process that inherits a channel, as the Agent does,
// while the parent plays nd-manager: either a small but complete one, or one that follows a script.

#include "libnetdata/libnetdata.h"
#include "spawn_server_internals.h"

#if defined(SPAWN_SERVER_MANAGER_CLIENT)

int spawn_manager_test_program(int argc, const char **argv);
void spawn_manager_tests(const char *argv0);

static const char *tester;

#define require(condition) do {                                                                              \
    if(!(condition)) {                                                                                       \
        fprintf(stderr, "FAILED %s:%d: %s (errno %d, %s)\n", __FUNCTION__, __LINE__, #condition, errno, strerror(errno)); \
        exit(1);                                                                                             \
    }                                                                                                        \
} while(0)

// --------------------------------------------------------------------------------------------------------------------
// the programs the fake manager starts: spawn-tester manager run WHAT [ARG...]

static int test_program(int argc, const char **argv) {
    const char *what = argv[0];
    struct rlimit no_core = { 0, 0 };
    setrlimit(RLIMIT_CORE, &no_core);

    for(int fd = 3; fd < 256 ; fd++)
        if(fcntl(fd, F_GETFD) != -1) return 90; // nothing else may be inherited

    if(!strcmp(what, "exit")) return atoi(argv[1]);
    if(!strcmp(what, "raise")) { raise(atoi(argv[1])); return 91; }
    if(!strcmp(what, "pid")) { printf("%d\n", getpid()); return 0; }
    if(!strcmp(what, "args")) {
        for(int i = 1; i < argc ;i++) printf("[%s]", argv[i]);
        printf("\n");
        return 0;
    }
    if(!strcmp(what, "cat")) {
        char line[256];
        while(fgets(line, sizeof(line), stdin)) { fputs(line, stdout); fflush(stdout); }
        return 5;
    }
    if(!strcmp(what, "hang") || !strcmp(what, "stubborn")) {
        if(*what == 's') signal(SIGTERM, SIG_IGN);
        printf("ready\n"); fflush(stdout);
        for(;;) pause();
    }
    if(!strcmp(what, "output")) { // more than a pipe holds, after stdin closes
        char buf[16384] = { 0 };
        while(read(STDIN_FILENO, buf, 1) > 0) ;
        for(size_t i = 0; i < 128 ;i++)
            for(size_t done = 0; done < sizeof(buf) ;) {
                ssize_t n = write(STDOUT_FILENO, buf + done, sizeof(buf) - done);
                if(n <= 0) return 92;
                done += n;
            }
        return 23;
    }
    return 93;
}

// --------------------------------------------------------------------------------------------------------------------
// the manager's side

typedef struct {
    struct json_object *json;
    int fds[4];
} REQUEST;

static void request_close(REQUEST *rq) {
    for(size_t i = 0; i < 4 ;i++) if(rq->fds[i] != -1) { close(rq->fds[i]); rq->fds[i] = -1; }
    if(rq->json) json_object_put(rq->json);
    rq->json = NULL;
}

// Returns false when the client has gone. Skips the packets of test_fill_channel().
static bool request_receive(int channel, REQUEST *rq) {
    static char data[70000];
    for(;;) {
        char control[CMSG_SPACE(sizeof(int) * 8)] __attribute__((aligned(sizeof(size_t))));
        struct iovec iov = { data, sizeof(data) - 1 };
        struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1, .msg_control = control, .msg_controllen = sizeof(control) };
        ssize_t n = recvmsg(channel, &msg, MSG_CMSG_CLOEXEC);
        if(n < 0 && errno == EINTR) continue;
        if(n <= 0) return false;
        struct cmsghdr *cmsg = CMSG_FIRSTHDR(&msg);
        if(!cmsg) continue;

        require(cmsg->cmsg_type == SCM_RIGHTS && cmsg->cmsg_len == CMSG_LEN(sizeof(int) * 4) && !CMSG_NXTHDR(&msg, cmsg));
        memcpy(rq->fds, CMSG_DATA(cmsg), sizeof(rq->fds));
        data[n] = '\0';
        rq->json = json_tokener_parse(data);
        require(n <= 65536 && rq->json && json_object_object_length(rq->json) == 3);
        return true;
    }
}

static struct json_object *request_member(REQUEST *rq, const char *key) {
    struct json_object *j;
    require(json_object_object_get_ex(rq->json, key, &j));
    return j;
}

static void send_text(int fd, const char *txt, size_t len) {
    // the client may have closed its end
    ssize_t n = send(fd, txt, len, MSG_NOSIGNAL);
    (void)n;
}

static void send_json(int fd, const char *fmt, ...) {
    char buf[1024];
    va_list args;
    va_start(args, fmt);
    int len = vsnprintf(buf, sizeof(buf), fmt, args);
    va_end(args);
    send_text(fd, buf, len);
}

typedef struct child {
    pid_t pid;
    int status;
    usec_t kill_at;
    bool killed;
    struct child *prev, *next;
} CHILD;

static pid_t start_program(REQUEST *rq) {
    struct json_object *args = request_member(rq, "args");
    size_t n = json_object_array_length(args);
    const char **argv = callocz(n + 4, sizeof(*argv));
    argv[0] = tester; argv[1] = "manager"; argv[2] = "run";
    for(size_t i = 0; i < n ;i++) argv[i + 3] = json_object_get_string(json_object_array_get_idx(args, i));

    pid_t pid = fork();
    if(pid == 0) {
        for(int i = 0; i < 3 ;i++) dup2(rq->fds[i], i);
        setpgid(0, 0);
        signal(SIGPIPE, SIG_DFL);
        execv(tester, (char **)argv);
        _exit(127);
    }
    require(pid > 0);
    freez(argv);
    return pid;
}

// Behaves like nd-manager's launcher, with a grace of 300 ms. Checks the environment of each request.
static void peer_launcher(int channel) {
    CHILD *children = NULL;
    bool connected = true;
    while(connected || children) {
        struct pollfd pfd = { .fd = connected ? channel : -1, .events = POLLIN };
        poll(&pfd, 1, 5);

        if(pfd.revents) {
            REQUEST rq = { 0 };
            if(!(connected = request_receive(channel, &rq))) continue;

            struct json_object *j, *env = request_member(&rq, "env");
            require(json_object_object_get_ex(env, "NETDATA_TEST_VALUE", &j) &&
                    !strcmp(json_object_get_string(j), "a \"b\"\\\n\t\x01 \xce\xb1"));
            require(json_object_object_get_ex(env, "NETDATA_TEST_EMPTY", &j) && !*json_object_get_string(j));
            json_object_object_foreach(env, name, value) {
                (void)value;
                require(!strncmp(name, "NETDATA_", 8) && strcmp(name, "NETDATA_MANAGER_FD") != 0 &&
                        strcmp(name, "NETDATA_MANAGER_PROGRAMS") != 0 && strcmp(name, "NETDATA_TEST_BINARY") != 0);
            }

            const char *program = json_object_get_string(request_member(&rq, "program"));
            if(!strcmp(program, "refused.plugin"))
                send_json(rq.fds[3], "{\"refused\":{\"reason\":\"the \\\"policy\\\" says no\"}}\n");
            else {
                require(!strcmp(program, "good.plugin"));
                CHILD *c = callocz(1, sizeof(*c));
                c->pid = start_program(&rq);
                c->status = rq.fds[3]; rq.fds[3] = -1;
                send_json(c->status, "{\"started\":{\"pid\":%d}}\n", c->pid);
                DOUBLE_LINKED_LIST_APPEND_ITEM_UNSAFE(children, c, prev, next);
            }
            request_close(&rq);
        }

        for(CHILD *c = children, *next; c ;c = next) {
            next = c->next;
            int st;
            struct pollfd s = { .fd = c->status, .events = POLLIN | POLLRDHUP };
            if(waitpid(c->pid, &st, WNOHANG) == c->pid) {
                send_json(c->status, "{\"exited\":{\"wait_status\":%d}}\n", st);
                close(c->status);
                DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(children, c, prev, next);
                freez(c);
            }
            else if(!c->kill_at && poll(&s, 1, 0) > 0) {
                kill(-c->pid, SIGTERM);
                c->kill_at = now_monotonic_usec() + 300 * USEC_PER_MS;
            }
            else if(c->kill_at && !c->killed && now_monotonic_usec() >= c->kill_at) {
                kill(-c->pid, SIGKILL);
                c->killed = true;
            }
        }
    }
}

#define STARTED "{\"started\":{\"pid\":4194304}}\n"  // above the largest pid Linux gives

static const struct { const char *txt; size_t len; } malformed[] = {
#define LINE(s) { s, sizeof(s) - 1 }
    LINE("\n"), LINE("x\n"), LINE("null\n"), LINE("[]\n"), LINE("{}\n"), LINE("{\"started\":{\"pid\":1}\n"),
    LINE("{\"started\":{}}\n"), LINE("{\"started\":5}\n"), LINE("{\"started\":{\"pid\":0}}\n"),
    LINE("{\"started\":{\"pid\":-1}}\n"), LINE("{\"started\":{\"pid\":\"7\"}}\n"),
    LINE("{\"started\":{\"pid\":4294967297}}\n"), LINE("{\"started\":{\"pid\":7}} x\n"),
    LINE("{\"started\":{\"pid\":7},\"exited\":{\"wait_status\":0}}\n"), LINE("{\"started\":{\"pid\":7}}\0\n"),
    LINE("{\"refused\":{}}\n"), LINE("{\"refused\":{\"reason\":5}}\n"), LINE("{\"paused\":{}}\n"),
    LINE("{\"exited\":{\"wait_status\":-1}}\n"), LINE("{\"exited\":{\"wait_status\":4991}}\n"), // stopped, not exited
    LINE("{\"exited\":{\"wait_status\":4294967296}}\n"), LINE("{\"exited\":{\"wait_status\":true}}\n"),
#undef LINE
};

// Answers with each malformed line, first instead of the start and then instead of the exit.
static void peer_malformed(int channel) {
    REQUEST rq = { 0 };
    for(size_t i = 0; request_receive(channel, &rq) ;i++) {
        bool started = i >= _countof(malformed) + 1;
        size_t n = i % (_countof(malformed) + 1);
        if(started) send_text(rq.fds[3], STARTED, sizeof(STARTED) - 1);
        if(n < _countof(malformed))
            send_text(rq.fds[3], malformed[n].txt, malformed[n].len);
        else {
            CLEAN_CHAR_P *endless = mallocz(100000);
            memset(endless, 'x', 100000);
            send_text(rq.fds[3], endless, 100000);
        }
        // Keep the connection: only what was sent tells the client. It must then ask for a stop.
        struct pollfd s = { .fd = rq.fds[3], .events = POLLIN | POLLRDHUP };
        require(poll(&s, 1, 5000) == 1);
        request_close(&rq);
    }
}

// One byte at a time, then everything at once.
static void peer_split(int channel) {
    REQUEST rq = { 0 };
    const char all[] = STARTED "{\"exited\":{\"wait_status\":1792}}\n";
    require(request_receive(channel, &rq));
    for(size_t i = 0; i < sizeof(all) - 1 ;i++) {
        send_text(rq.fds[3], &all[i], 1);
        sleep_usec(5 * USEC_PER_MS);
    }
    request_close(&rq);
    while(request_receive(channel, &rq)) {
        send_text(rq.fds[3], all, sizeof(all) - 1);
        request_close(&rq);
    }
}

static void peer_dies_at_once(int channel) { shutdown(channel, SHUT_RDWR); }
static void peer_dies_with_request_queued(int channel __maybe_unused) { sleep_usec(300 * USEC_PER_MS); }
static void peer_dies_after_request(int channel) {
    REQUEST rq = { 0 };
    require(request_receive(channel, &rq));
    request_close(&rq);
}
static void peer_dies_in_first_status(int channel) {
    REQUEST rq = { 0 };
    require(request_receive(channel, &rq));
    send_text(rq.fds[3], STARTED, 10);
    request_close(&rq);
}

// After the start: the first request loses its manager cleanly, the second in the middle of a status, the third
// while the program is being stopped. The client waits in a different way each time.
static void peer_dies_while_running(int channel) {
    for(size_t i = 0; i < 6 ;i++) {
        REQUEST rq = { 0 };
        require(request_receive(channel, &rq));
        send_text(rq.fds[3], STARTED, sizeof(STARTED) - 1);
        if(i % 2) send_text(rq.fds[3], "{\"exited\":{\"wait", 16);
        if(i >= 3) {
            struct pollfd s = { .fd = rq.fds[3], .events = POLLIN | POLLRDHUP };
            require(poll(&s, 1, 5000) == 1);
        }
        else
            sleep_usec(200 * USEC_PER_MS);
        request_close(&rq);
    }
}

static void peer_never_answers(int channel) {
    REQUEST rq = { 0 };
    require(request_receive(channel, &rq));
    // The client gives up by closing its end, so that the manager stops what it may still start.
    struct pollfd s = { .fd = rq.fds[3], .events = POLLIN | POLLRDHUP };
    require(poll(&s, 1, 5000) == 1 && s.revents & POLLHUP);
    request_close(&rq);
}

static void peer_starts_late(int channel) {
    sleep_usec(1000 * USEC_PER_MS);
    peer_launcher(channel);
}

static void peer_never_reads(int channel) {
    struct pollfd s = { .fd = channel, .events = POLLRDHUP };
    require(poll(&s, 1, 10000) == 1);
}

static void peer_idle(int channel) {
    char byte;
    require(recv(channel, &byte, 1, 0) == 0);
}

// --------------------------------------------------------------------------------------------------------------------
// the client's side

static POPEN_INSTANCE *start(const char *arguments) {
    POPEN_INSTANCE *pi = spawn_popen_run_managed("good.plugin", arguments);
    require(pi);
    return pi;
}

static void read_line(POPEN_INSTANCE *pi, char *buf, size_t size) {
    size_t len = 0;
    while(len < size - 1) {
        struct pollfd pfd = { .fd = spawn_popen_read_fd(pi), .events = POLLIN };
        require(poll(&pfd, 1, 5000) == 1 && read(pfd.fd, &buf[len], 1) == 1);
        if(buf[len] == '\n') break;
        len++;
    }
    buf[len] = '\0';
}

static POPEN_INSTANCE *start_ready(const char *arguments) {
    POPEN_INSTANCE *pi = start(arguments);
    char line[16];
    read_line(pi, line, sizeof(line));
    require(!strcmp(line, "ready"));
    return pi;
}

static bool process_has_socket(pid_t pid, ino_t inode) {
    char path[64], link[128], wanted[64];
    snprintfz(wanted, sizeof(wanted), "socket:[%llu]", (unsigned long long)inode);
    snprintfz(path, sizeof(path), "/proc/%d/fd", pid);
    DIR *dir = opendir(path);
    require(dir);
    bool found = false;
    struct dirent *de;
    while((de = readdir(dir))) {
        char name[sizeof(path) + sizeof(de->d_name) + 1];
        snprintfz(name, sizeof(name), "%s/%s", path, de->d_name);
        ssize_t n = readlink(name, link, sizeof(link) - 1);
        if(n <= 0) continue;
        link[n] = '\0';
        found |= !strcmp(link, wanted);
    }
    closedir(dir);
    return found;
}

static void client_channel(void) {
    int fd = spawn_manager_init();
    require(fd == 3 && (fcntl(fd, F_GETFD) & FD_CLOEXEC));
    require(!getenv("NETDATA_MANAGER_FD") && !getenv("NETDATA_MANAGER_PROGRAMS"));
    require(spawn_manager_init() == fd);
    require(spawn_manager_offers("good.plugin") && spawn_manager_offers("refused.plugin"));
    require(!spawn_manager_offers("good") && !spawn_manager_offers("d.plugin") && !spawn_manager_offers("") &&
            !spawn_manager_offers(NULL) && !spawn_manager_offers("good.plugin refused.plugin"));

    struct stat st;
    require(fstat(fd, &st) == 0 && process_has_socket(getpid(), st.st_ino));
    for(size_t i = 0; i < 2 ;i++) { // the daemon creates a second server after changing user
        require(netdata_main_spawn_server_init("test", 0, NULL));
        require(!process_has_socket(spawn_server_pid(netdata_main_spawn_server), st.st_ino));
        POPEN_INSTANCE *pi = spawn_popen_run("test -z \"${NETDATA_MANAGER_FD+x}${NETDATA_MANAGER_PROGRAMS+x}\" "
                                             "&& echo ready && exec sleep 60");
        require(pi);
        char line[16];
        read_line(pi, line, sizeof(line));
        require(!strcmp(line, "ready") && !process_has_socket(spawn_popen_pid(pi), st.st_ino));
        require(spawn_popen_kill(pi, 0) == 0);
        netdata_main_spawn_server_cleanup();
    }
}

// Without spawn_manager_init() of our own, the first spawn server must do it.
static void client_channel_lazy(void) {
    struct stat st;
    require(fstat(3, &st) == 0 && netdata_main_spawn_server_init("test", 0, NULL));
    require(spawn_manager_offers("good.plugin") && !getenv("NETDATA_MANAGER_FD"));
    require(!process_has_socket(spawn_server_pid(netdata_main_spawn_server), st.st_ino));
    netdata_main_spawn_server_cleanup();
}

static void client_no_channel(void) {
    require(spawn_manager_init() == -1 && !spawn_manager_offers("good.plugin"));
    require(!spawn_popen_run_managed("good.plugin", "exit 0"));
    require(!getenv("NETDATA_MANAGER_FD") && !getenv("NETDATA_MANAGER_PROGRAMS"));
    // whatever the variable named is not ours to change
    require(fcntl(3, F_GETFD) == 0 && fcntl(STDERR_FILENO, F_GETFD) == 0);
}

static void client_exit_codes(void) {
    static const struct { const char *args; int wait, shutdown; } cases[] = {
        { "exit 0", 0, 0 }, { "exit 7", 7, 7 }, { "exit 137", 137, 137 },
        { "raise 15", 0, 0 }, { "raise 13", 0, 0 }, { "raise 6", -1, -1 }, { "raise 9", -1, SPAWN_POPEN_RC_KILLED },
    };
    for(size_t i = 0; i < _countof(cases) ;i++) {
        require(spawn_popen_wait(start(cases[i].args)) == cases[i].wait);

        int code = -5;
        require(spawn_popen_timedwait(start(cases[i].args), 5000, &code) == SPAWN_TIMEDWAIT_EXITED);
        require(code == cases[i].wait);

        require(spawn_popen_kill(start(cases[i].args), 5000) == cases[i].wait);

        bool external = false;
        require(spawn_popen_shutdown(start(cases[i].args), 5000, &external) == cases[i].shutdown);
        require(external == !strcmp(cases[i].args, "raise 9"));
    }
}

static void client_io(void) {
    char line[256];
    POPEN_INSTANCE *pi = start("cat");
    for(size_t i = 0; i < 100 ;i++) {
        require(write(spawn_popen_write_fd(pi), "FUNCTION x\n", 11) == 11);
        read_line(pi, line, sizeof(line));
        require(!strcmp(line, "FUNCTION x"));
    }
    require(spawn_popen_shutdown(pi, 5000, NULL) == 5); // exits because stdin closes

    pi = start("cat");
    require(fputs("hello\n", spawn_popen_stdin(pi)) >= 0 && fflush(spawn_popen_stdin(pi)) == 0);
    require(fgets(line, sizeof(line), spawn_popen_stdout(pi)) && !strcmp(line, "hello\n"));
    require(spawn_popen_wait(pi) == 5);

    pi = start("pid");
    read_line(pi, line, sizeof(line));
    require(spawn_popen_pid(pi) == atoi(line) && spawn_popen_wait(pi) == 0);

    pi = start("args 1 'a b' \"c \\\"d\\\"\" --x=\"e f\"g '' \\$HOME \xce\xb1");
    read_line(pi, line, sizeof(line));
    require(!strcmp(line, "[1][a b][c \"d\"][--x=e fg][][$HOME][\xce\xb1]") && spawn_popen_wait(pi) == 0);

    require(spawn_popen_shutdown(start("output"), 5000, NULL) == 23);   // drained
    require(spawn_popen_kill(start("output"), 5000) == 0);              // not drained: SIGPIPE
}

static void client_stop(void) {
    int code;
    usec_t began = now_monotonic_usec();
    POPEN_INSTANCE *pi = start_ready("hang");
    require(spawn_popen_timedwait(pi, 0, &code) == SPAWN_TIMEDWAIT_RUNNING);
    require(spawn_popen_timedwait(pi, 200, &code) == SPAWN_TIMEDWAIT_RUNNING);
    require(now_monotonic_usec() - began >= 200 * USEC_PER_MS);
    require(kill(spawn_popen_pid(pi), 0) == 0);
    require(spawn_popen_kill(pi, 0) == 0); // SIGTERM

    bool external = true;
    require(spawn_popen_shutdown(start_ready("hang"), 100, &external) == 0 && !external);
    require(spawn_popen_kill(start_ready("stubborn"), 100) == -1);
    external = true;
    require(spawn_popen_shutdown(start_ready("stubborn"), 100, &external) == -1 && !external); // our own SIGKILL

    pi = start_ready("stubborn");
    require(kill(spawn_popen_pid(pi), SIGKILL) == 0);
    require(spawn_popen_shutdown(pi, 5000, &external) == SPAWN_POPEN_RC_KILLED && external);
    require(now_monotonic_usec() - began < 10 * USEC_PER_SEC);
}

// Runs fn() with stderr in a file and returns what it logged.
static void capture_log(void (*fn)(void), char *buf, size_t size) {
    FILE *fp = tmpfile();
    require(fp);
    fflush(stderr);
    int saved = dup(STDERR_FILENO);
    require(saved != -1 && dup2(fileno(fp), STDERR_FILENO) != -1);
    fn();
    fflush(stderr);
    dup2(saved, STDERR_FILENO);
    close(saved);
    rewind(fp);
    size_t n = fread(buf, 1, size - 1, fp);
    buf[n] = '\0';
    fclose(fp);
}

static void refused_starts(void) {
    require(!spawn_popen_run_managed("refused.plugin", "--password hunter2"));
    require(!spawn_popen_run_managed("good.plugin", "--password 'hunter2"));      // quote not closed
    require(!spawn_popen_run_managed("good.plugin", "--password hunter2\xff"));   // not UTF-8
    require(spawn_popen_wait(start("exit 3 hunter2 >hunter2")) == 3);             // warns
    CLEAN_CHAR_P *big = mallocz(70001);
    memset(big, 'S', 70000);
    big[70000] = '\0';
    nd_setenv("NETDATA_TEST_BIG", big, 1);
    require(!spawn_popen_run_managed("good.plugin", "exit 0"));
    unsetenv("NETDATA_TEST_BIG");
}

static void client_refused(void) {
    static char log[200000];
    capture_log(refused_starts, log, sizeof(log));
    require(strstr(log, "policy") && strstr(log, "says no") && strstr(log, "is not closed") &&
            strstr(log, "not valid UTF-8") && strstr(log, "shell syntax") && strstr(log, "accepts up to 65536"));
    require(!strstr(log, "hunter2") && !strstr(log, "SSSS"));
    require(spawn_popen_wait(start("exit 4")) == 4); // the channel still works
}

static void *concurrent_caller(void *arg) {
    for(size_t i = 0; i < 5 ;i++) {
        char args[32], line[32], wanted[32];
        size_t token = (size_t)(uintptr_t)arg * 10 + i;
        snprintfz(args, sizeof(args), "args %zu", token);
        snprintfz(wanted, sizeof(wanted), "[%zu]", token);
        POPEN_INSTANCE *pi = start(args);
        read_line(pi, line, sizeof(line));
        require(!strcmp(line, wanted) && spawn_popen_wait(pi) == 0);
    }
    return NULL;
}

static void run_concurrent_callers(void) {
    pthread_t threads[16];
    for(size_t i = 0; i < _countof(threads) ;i++)
        require(pthread_create(&threads[i], NULL, concurrent_caller, (void *)(uintptr_t)i) == 0);
    for(size_t i = 0; i < _countof(threads) ;i++)
        require(pthread_join(threads[i], NULL) == 0);
}

static void client_malformed(void) {
    for(size_t i = 0; i <= _countof(malformed) ;i++)
        require(!spawn_popen_run_managed("good.plugin", ""));

    for(size_t i = 0; i <= _countof(malformed) ;i++) {
        POPEN_INSTANCE *pi = start("");
        int code = 5;
        require(spawn_popen_timedwait(pi, 5000, &code) == SPAWN_TIMEDWAIT_ERROR);
        require(spawn_popen_timedwait(pi, 5000, &code) == SPAWN_TIMEDWAIT_ERROR && code == 5);
        require(spawn_popen_kill(pi, 5000) == -1);
    }
}

static void client_split(void) {
    int code = -1;
    POPEN_INSTANCE *pi = start("");
    require(spawn_popen_pid(pi) == 4194304);
    require(spawn_popen_timedwait(pi, 20, &code) == SPAWN_TIMEDWAIT_RUNNING); // part of the line is there
    require(spawn_popen_timedwait(pi, 5000, &code) == SPAWN_TIMEDWAIT_EXITED && code == 7);

    require(spawn_popen_wait(start("")) == 7);
    require(spawn_popen_shutdown(start(""), 0, NULL) == 7);
    require(spawn_popen_kill(start(""), 0) == 7);
    require(spawn_popen_timedwait(start(""), 0, &code) == SPAWN_TIMEDWAIT_EXITED && code == 7);
}

static void client_start_fails(void) {
    usec_t began = now_monotonic_usec();
    for(size_t i = 0; i < 3 ;i++) {
        require(!spawn_popen_run_managed("good.plugin", ""));
        require(spawn_manager_offers("good.plugin")); // so that it never runs without its privileges
    }
    require(now_monotonic_usec() - began < 2 * USEC_PER_SEC);
}

static void client_manager_dies(void) {
    usec_t began = now_monotonic_usec();
    int code;
    bool external = true;
    require(spawn_popen_wait(start("")) == -1);
    POPEN_INSTANCE *pi = start("");
    require(spawn_popen_timedwait(pi, 5000, &code) == SPAWN_TIMEDWAIT_ERROR);
    require(spawn_popen_wait(pi) == -1);
    require(spawn_popen_shutdown(start(""), 5000, &external) == -1 && !external);
    require(spawn_popen_shutdown(start(""), 100, &external) == -1 && !external);
    require(spawn_popen_kill(start(""), 100) == -1);
    require(spawn_popen_kill(start(""), 0) == -1);
    require(now_monotonic_usec() - began < 4 * USEC_PER_SEC);
}

static size_t count_fds(void) {
    size_t n = 0;
    for(int fd = 0; fd < 1024 ;fd++) n += fcntl(fd, F_GETFD) != -1;
    return n;
}

static void client_descriptors(void) {
    require(spawn_popen_wait(start("exit 0")) == 0);
    size_t before = count_fds();
    char byte;

    for(size_t i = 0; i < 20 ;i++) {
        require(!spawn_popen_run_managed("refused.plugin", ""));
        require(!spawn_popen_run_managed("good.plugin", "'"));
        require(spawn_popen_kill(start("cat"), 0) >= -1);

        POPEN_INSTANCE *pi = start("exit 0");
        for(int fd = 5; fd < 1024 ;fd++) { // the test itself opened the lower ones
            int flags = fcntl(fd, F_GETFD);
            require(flags == -1 || flags & FD_CLOEXEC);
        }
        // Once the program is gone, no copy of its pipe ends may be left with us.
        struct pollfd pfd = { .fd = spawn_popen_read_fd(pi), .events = POLLIN };
        require(poll(&pfd, 1, 5000) == 1 && read(pfd.fd, &byte, 1) == 0);
        require(write(spawn_popen_write_fd(pi), "x", 1) == -1 && errno == EPIPE);
        require(spawn_popen_wait(pi) == 0);
    }
    require(count_fds() == before);
}

static void cancelled_start(void *arg) {
    require(!spawn_popen_run_managed("good.plugin", ""));
    *(usec_t *)arg = now_monotonic_usec();
}

// The start would otherwise wait for its full 10 seconds.
static void client_cancelled(void) {
    usec_t returned = 0;
    ND_THREAD *thread = nd_thread_create("CANCELLED", NETDATA_THREAD_OPTION_DEFAULT, cancelled_start, &returned);
    require(thread);
    sleep_usec(300 * USEC_PER_MS);
    usec_t cancelled = now_monotonic_usec();
    nd_thread_signal_cancel(thread);
    nd_thread_join(thread);
    require(returned >= cancelled && returned - cancelled < 2 * USEC_PER_SEC);
}

static void client_no_answer(void) {
    spawn_manager_start_timeout_ut = 300 * USEC_PER_MS;
    usec_t began = now_monotonic_usec();
    require(!spawn_popen_run_managed("good.plugin", ""));
    usec_t elapsed = now_monotonic_usec() - began;
    require(elapsed >= 300 * USEC_PER_MS && elapsed < 2 * USEC_PER_SEC);
}

// Fills the queue with packets that the peer skips, until not even one byte fits.
static void test_fill_channel(void) {
    int fd = spawn_manager_init(), small = 1;
    require(setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &small, sizeof(small)) == 0);
    static char filler[1024];
    for(size_t size = sizeof(filler); size ;)
        if(send(fd, filler, size, MSG_DONTWAIT) < 0) {
            require(errno == EAGAIN);
            size /= 2;
        }
}

static void client_queue_full(void) {
    test_fill_channel();
    usec_t began = now_monotonic_usec();
    run_concurrent_callers();
    require(now_monotonic_usec() - began >= 500 * USEC_PER_MS); // they did wait
}

static void client_queue_stays_full(void) {
    test_fill_channel();
    client_no_answer();
}

static void client_queue_full_cancelled(void) {
    test_fill_channel();
    client_cancelled();
}

// --------------------------------------------------------------------------------------------------------------------

static const struct {
    const char *name;
    void (*peer)(int channel);
    void (*client)(void);
    const char *fd;     // the value of NETDATA_MANAGER_FD, when not "3"
} cases[] = {
    { "channel", peer_idle, client_channel, NULL },
    { "channel taken by the spawn server", peer_idle, client_channel_lazy, NULL },
    { "fd is not a number", peer_idle, client_no_channel, "3x" },
    { "fd is standard", peer_idle, client_no_channel, "2" },
    { "fd is closed", peer_idle, client_no_channel, "200" },
    { "fd is not a socket", peer_idle, client_no_channel, "4" },
    { "exit codes and signals", peer_launcher, client_exit_codes, NULL },
    { "input, output and arguments", peer_launcher, client_io, NULL },
    { "stop and timeouts", peer_launcher, client_stop, NULL },
    { "refusals", peer_launcher, client_refused, NULL },
    { "descriptors", peer_launcher, client_descriptors, NULL },
    { "concurrent callers", peer_launcher, run_concurrent_callers, NULL },
    { "malformed status", peer_malformed, client_malformed, NULL },
    { "split and merged status", peer_split, client_split, NULL },
    { "manager is dead", peer_dies_at_once, client_start_fails, NULL },
    { "manager dies with the request queued", peer_dies_with_request_queued, client_start_fails, NULL },
    { "manager dies after the request", peer_dies_after_request, client_start_fails, NULL },
    { "manager dies in the first status", peer_dies_in_first_status, client_start_fails, NULL },
    { "manager dies while the program runs", peer_dies_while_running, client_manager_dies, NULL },
    { "manager never answers", peer_never_answers, client_no_answer, NULL },
    { "full queue", peer_starts_late, client_queue_full, NULL },
    { "queue stays full", peer_never_reads, client_queue_stays_full, NULL },
    { "cancelled while waiting for the answer", peer_never_answers, client_cancelled, NULL },
    { "cancelled while the queue is full", peer_never_reads, client_queue_full_cancelled, NULL },
};

int spawn_manager_test_program(int argc, const char **argv) {
    if(strcmp(argv[2], "run") == 0)
        return argc > 3 ? test_program(argc - 3, argv + 3) : 94;

    alarm(60); // a hang is a failure
    signal(SIGPIPE, SIG_IGN); // like the daemon
    size_t i = str2ul(argv[2]);
    require(i < _countof(cases));
    if(cases[i].peer != peer_idle)
        require(spawn_manager_init() == 3);
    cases[i].client();
    fprintf(stderr, "ok   %s\n", cases[i].name);
    return 0;
}

static void test_arguments_split(void) {
    static const struct { const char *line, *words; bool shell_syntax; } tests[] = {
        { "", "", false }, { "  \t\n ", "", false }, { "a", "[a]", false }, { " 1  -x\ty ", "[1][-x][y]", false },
        { "'a b' \"c d\"", "[a b][c d]", false }, { "a'b c'd\"e f\"", "[ab cde f]", false },
        { "'' \"\" x''", "[][][x]", false }, { "'a\\b'", "[a\\b]", false }, { "a\\ b \\'c", "[a b]['c]", false },
        { "\"a\\\"b\\\\c\\d\\$e\"", "[a\"b\\c\\d$e]", false }, { "a\\\nb", "[ab]", false }, { "a\\", "[a\\]", false },
        { "'it''s' \"it's\"", "[its][it's]", false }, { "a b c", "[a][b][c]", false },
        { "'$x > `y`' \\$x", "[$x > `y`][$x]", false }, { "x#y ~z", "[x#y][~z]", true }, { "a # don't $x", "[a]", false }, { "#a", "", false },
        { "a #b\nc", "[a][c]", false }, { "'#a' \\#b \"\"#c", "[#a][#b][#c]", false }, { "{a,b}", "[{a,b}]", true }, { "x#y z~", "[x#y][z~]", false },
        { "$HOME", "[$HOME]", true }, { "\"$HOME\"", "[$HOME]", true }, { "x 2>/dev/null", "[x][2>/dev/null]", true },
        { "a; b", "[a;][b]", true }, { "'a", NULL, false }, { "a \"b", NULL, false }, { "\"a\\\"", NULL, false },
    };
    for(size_t i = 0; i < _countof(tests) ;i++) {
        bool shell_syntax;
        const char **words = arguments_split(tests[i].line, &shell_syntax);
        require(!words == !tests[i].words);
        if(!words) continue;
        CLEAN_BUFFER *wb = buffer_create(0, NULL);
        for(size_t w = 0; words[w] ;w++) buffer_sprintf(wb, "[%s]", words[w]);
        freez(words);
        if(strcmp(buffer_tostring(wb), tests[i].words) != 0 || shell_syntax != tests[i].shell_syntax) {
            fprintf(stderr, "FAILED: <%s> is split as %s\n", tests[i].line, buffer_tostring(wb));
            exit(1);
        }
    }
}

void spawn_manager_tests(const char *argv0) {
    tester = argv0;
    test_arguments_split();

    for(size_t i = 0; i < _countof(cases) ;i++) {
        int channel[2];
        require(socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, channel) == 0);
        pid_t pid = fork();
        require(pid != -1);
        if(pid == 0) {
            int high = fcntl(channel[1], F_DUPFD, 100), null = open("/dev/null", O_RDWR);
            if(high == -1 || null == -1 || dup2(high, 3) != 3 || dup2(null, 4) != 4) _exit(70);
            for(int fd = 5; fd < 256 ;fd++) close(fd);
            setenv("NETDATA_MANAGER_FD", cases[i].fd ? cases[i].fd : "3", 1);
            setenv("NETDATA_MANAGER_PROGRAMS", "good.plugin refused.plugin", 1);
            setenv("NETDATA_TEST_VALUE", "a \"b\"\\\n\t\x01 \xce\xb1", 1);
            setenv("NETDATA_TEST_EMPTY", "", 1);
            setenv("NETDATA_TEST_BINARY", "\xff\xfe", 1);
            setenv("OTHER_VARIABLE", "x", 1);
            char number[16];
            snprintf(number, sizeof(number), "%zu", i);
            execl(argv0, argv0, "manager", number, NULL);
            _exit(71);
        }
        close(channel[1]);
        cases[i].peer(channel[0]);
        close(channel[0]);
        int status = 0;
        require(waitpid(pid, &status, 0) == pid);
        if(status != 0) {
            fprintf(stderr, "FAILED: %s (wait status %d)\n", cases[i].name, status);
            exit(1);
        }
    }
}

#endif
