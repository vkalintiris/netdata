// SPDX-License-Identifier: GPL-3.0-or-later

#include "sqlite_functions.h"

#define MAX_PREPARED_THREAD_STATEMENTS (32)

static SPINLOCK JudyL_thread_stmt_lock = SPINLOCK_INITIALIZER;
static Pvoid_t JudyL_thread_stmt_pool = NULL;

// Per-thread cache of prepared statements, and the contract that governs its lifetime.
//
// THE RULES (all four are load-bearing; breaking any one reintroduces a shutdown crash):
//
//  1. NO DECISION ABOUT POOL OWNERSHIP is made on an unlocked read of
//     sqlite_databases_closed. An unlocked pre-check in
//     finalize_self_prepared_sql_statements() was the double-free: the reader could be told
//     "not closed", block on the lock, and free a pool that the teardown thread had already
//     freed. (#20731 added such a pre-check after #20536 had removed the sibling one from that
//     same function. Do not add it back.)
//     Note this rule is about POOL OWNERSHIP only. The flag is deliberately read unlocked
//     elsewhere, where a stale answer is harmless: REQUIRE_HEALTH_DB_OPEN() uses it as a hint,
//     and sqlite_close_databases() stores it before taking the lock so that new work is
//     refused as early as possible.
//  2. Every find and mutation of a JudyL_thread_stmt_pool entry happens under
//     JudyL_thread_stmt_lock. The owner DETACHES its entry under that lock and then finalizes
//     and frees the detached pool with no lock held, inside a lifetime lease (see SQLITE
//     LIFETIME below): sqlite3_finalize() takes the connection mutex and must not run under a
//     lock other threads spin on.
//  3. THE JUDYL ARRAY IS THE AUTHORITY for pool lifetime, not thread_stmt_pool. Self cleanup
//     frees only the entry the array maps for gettid_cached() and deletes that key. Nothing
//     else frees a pool at all: finalize_all_prepared_sql_statements() only REPORTS the pools
//     it finds and suppresses the teardown (see rule 4), so a pool is only ever released by
//     its own owner. thread_stmt_pool is a same-thread cache for prepare_statement(); the
//     lookup, not the cache, decides what exists.
//  4. NO TEARDOWN PATH WRITES ANOTHER THREAD'S THREAD-LOCAL STORAGE - not the pool
//     pointer, not the caller's cached sqlite3_stmt * slot. It is tempting to have the
//     finalizer NULL the owner's slots so they cannot be reused after finalization, but
//     finalize_all_prepared_sql_statements() exists precisely for pools whose owner did
//     NOT clean up, and such an owner's TLS block may no longer have a valid lifetime.
//     Holding the locks does not prolong it.
//
// WHAT PROTECTS A STATEMENT THAT IS STILL IN USE is not this struct - it is
// sqlite_teardown_unsafe (see below). When any pooled-statement owner might still be
// running, teardown is suppressed entirely and nothing is finalized out from under it.
//
// THE OWNER SET IS AN ENUMERATED INVARIANT, NOT ONE THIS CODE ENFORCES. Today the only threads
// that register here are HEALTH (KeptStatements in src/crates/netdata-agent/src/sql.rs, which
// frees them before the thread ends) and the ML threads - both the TRAIN[N]
// workers and the detection thread reach the direct prepare_statement() sites in ml.cc, which
// is why both call finalize_self_prepared_sql_statements() at the end of their loops. Every ML
// thread is joined by ml_stop_threads() before teardown.
// So in a correct shutdown finalize_all_prepared_sql_statements() finds NOTHING and is a
// pure diagnostic. IF YOU ADD A prepare_statement() CALLER ON A THREAD THAT IS
// NEITHER JOINED BEFORE TEARDOWN NOR GUARANTEED TO RUN
// finalize_self_prepared_sql_statements(), you MUST extend the liveness check that sets
// sqlite_teardown_unsafe, or you reintroduce the use-after-free.
struct stmt_pool_s {
    int count;
    bool overflow_reported;
    pid_t thread_id;
    char *name;
    void *stmt[MAX_PREPARED_THREAD_STATEMENTS];
};

// Same-thread cache only. Rule 3: the JudyL array, not this pointer, decides what exists.
__thread struct stmt_pool_s *thread_stmt_pool = NULL;

long long def_journal_size_limit = 16777216;

bool sqlite_databases_closed;

// One-way latch: "someone may still be using SQLite, so tearing it down would be a
// use-after-free". Set on every shutdown path that gives up waiting for a SQLite user
// instead of proving it finished, and checked by every teardown entry point -
// ml_fini() and sqlite_close_databases().
//
// When it is set we deliberately leak: the METADATA, CONTEXT and ML handles stay open and
// statements stay unfinalized until the process exits and the OS reclaims everything.
// sqlite_databases_closed is still set in that case, so no NEW work is admitted; only the
// destruction is skipped.
static bool sqlite_teardown_unsafe = false;

// The first reason, kept for the status file (agent-events). Callers pass string literals.
static const char *sqlite_teardown_unsafe_first_reason = NULL;

static void sqlite_teardown_unsafe_note_reason(const char *reason)
{
    const char *expected = NULL;
    __atomic_compare_exchange_n(&sqlite_teardown_unsafe_first_reason, &expected,
                                reason ? reason : "a SQLite user may still be running",
                                false, __ATOMIC_RELEASE, __ATOMIC_RELAXED);
}

// Every distinct reason is logged, not just the first: when several conditions fire, the list
// is what tells a triage pass which one actually drove the decision.
void sqlite_mark_teardown_unsafe(const char *reason)
{
    sqlite_teardown_unsafe_note_reason(reason);

    bool was_set = __atomic_exchange_n(&sqlite_teardown_unsafe, true, __ATOMIC_RELEASE);

    nd_log_daemon(
        NDLP_WARNING,
        "SQL: %s SQLite teardown: %s. Databases and statements are leaked deliberately; "
        "the process is exiting.",
        was_set ? "also suppressing" : "suppressing",
        reason ? reason : "a SQLite user may still be running");
}

bool sqlite_teardown_is_unsafe(void)
{
    return __atomic_load_n(&sqlite_teardown_unsafe, __ATOMIC_ACQUIRE);
}

const char *sqlite_teardown_unsafe_reason(void)
{
    return __atomic_load_n(&sqlite_teardown_unsafe_first_reason, __ATOMIC_ACQUIRE);
}

// --------------------------------------------------------------------------------------------------------------------
// SQLITE LIFETIME
//
// No global lock is held across a SQLite call. The shared connections are serialized, so every prepare,
// finalize and close waits for its connection's mutex; holding a process-wide lock across such
// a call let one slow statement on METADATA stall every SQLite user in the agent - including exiting ML
// threads, which turned into shutdown watchdog aborts, and 3600s spinlock deadlock fatals during normal
// running. Instead, each operation that uses a shared handle takes a LEASE:
//
//  - prepare_statement() / simple_prepare_statement(): a DATABASE lease, refused once the databases are
//    closed or a teardown has started. A pooled statement is registered before the lease is released.
//  - finalize_self_prepared_sql_statements(): a CLEANUP lease, refused once a teardown has started. A refused
//    owner leaves its pool registered, and the teardown walk that runs after the gate reports it and
//    suppresses the teardown.
//
// sqlite_close_databases() sets the gate, then drains the leases with a deadline. On timeout it latches
// sqlite_teardown_unsafe and leaks (the existing policy) instead of destroying anything under an operation that
// is still inside SQLite. sqlite_lifetime_mutex guards only the flags and the counter and is never held across a
// SQLite call, except sqlite3_initialize(), which takes no connection mutex.
//
// sqlite3_shutdown() is never called: the process ends anyway, and it would crash a thread that still has a
// connection of its own.
//
// Scope: a slow statement still delays the other users of ITS connection, which share that connection's
// mutex; it no longer delays anyone else.

#define SQLITE_LEASE_DRAIN_TIMEOUT_UT (5 * USEC_PER_SEC)

static netdata_mutex_t sqlite_lifetime_mutex;
static netdata_cond_t sqlite_lifetime_cond;
static size_t sqlite_leases = 0;
static bool sqlite_teardown_gate = false;       // sqlite_close_databases() has started draining

static void __attribute__((constructor)) sqlite_lifetime_init(void) {
    netdata_mutex_init(&sqlite_lifetime_mutex);
    netdata_cond_init(&sqlite_lifetime_cond);
}

// Set only by sqlite_lease_unittest(): tells it that a thread now holds a database lease, i.e. that it is entering
// sqlite3_prepare_v2(). NULL in production.
static void (*sqlite_lease_acquired_test_hook)(void) = NULL;

static bool sqlite_lease_acquire_database(void)
{
    netdata_mutex_lock(&sqlite_lifetime_mutex);
    bool ok = !__atomic_load_n(&sqlite_databases_closed, __ATOMIC_ACQUIRE) && !sqlite_teardown_gate;
    if (ok)
        sqlite_leases++;
    netdata_mutex_unlock(&sqlite_lifetime_mutex);

    void (*hook)(void) = __atomic_load_n(&sqlite_lease_acquired_test_hook, __ATOMIC_ACQUIRE);
    if (unlikely(ok && hook))
        hook();

    return ok;
}

static bool sqlite_lease_acquire_cleanup(void)
{
    netdata_mutex_lock(&sqlite_lifetime_mutex);
    bool ok = !sqlite_teardown_gate;
    if (ok)
        sqlite_leases++;
    netdata_mutex_unlock(&sqlite_lifetime_mutex);
    return ok;
}

static void sqlite_lease_release(void)
{
    netdata_mutex_lock(&sqlite_lifetime_mutex);
    if (--sqlite_leases == 0)
        netdata_cond_broadcast(&sqlite_lifetime_cond);
    netdata_mutex_unlock(&sqlite_lifetime_mutex);
}

// Must be called with sqlite_lifetime_mutex held, after the gate is set. Returns true when no lease is active.
static bool sqlite_leases_drain_locked(usec_t timeout_ut)
{
    usec_t deadline = now_monotonic_usec() + timeout_ut;
    while (sqlite_leases) {
        usec_t now = now_monotonic_usec();
        if (now >= deadline)
            break;
        (void) netdata_cond_timedwait(&sqlite_lifetime_cond, &sqlite_lifetime_mutex, (deadline - now) * NSEC_PER_USEC);
    }
    return sqlite_leases == 0;
}

SQLITE_API int sqlite3_exec_monitored(
    sqlite3 *db,                               /* An open database */
    const char *sql,                           /* SQL to be evaluated */
    int (*callback)(void*,int,char**,char**),  /* Callback function */
    void *data,                                /* 1st argument to callback */
    char **errmsg                              /* Error msg written here */
) {
    internal_fatal(!nd_thread_runs_sql(), "THIS THREAD CANNOT RUN SQL");

    int rc = sqlite3_exec(db, sql, callback, data, errmsg);
    pulse_sqlite3_query_completed(rc == SQLITE_OK, rc == SQLITE_BUSY, rc == SQLITE_LOCKED);
    return rc;
}

// Also a connection that only reads it.
static bool is_metadata(sqlite3 *database)
{
    const char *name = "netdata-meta.db", *filename = sqlite3_db_filename(database, "main");
    size_t length = filename ? strlen(filename) : 0;
    return database == db_meta || (length > strlen(name) && strcmp(&filename[length - strlen(name)], name) == 0);
}

static bool mark_database_to_recover(sqlite3_stmt *res, sqlite3 *database, int rc)
{

    if (!res && !database)
        return false;

    if (!database)
        database = sqlite3_db_handle(res);

    if (is_metadata(database)) {
        char recover_file[FILENAME_MAX + 1];
        snprintfz(recover_file, FILENAME_MAX, "%s/.netdata-meta.db.%s", netdata_configured_cache_dir, SQLITE_CORRUPT == rc ? "recover" : "delete" );
        int fd = open(recover_file, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
        if (fd >= 0) {
            close(fd);
            return true;
        }
    }
    return false;
}

// A corrupt metadata database is only found by whatever statement happens to read the damaged pages, and most of
// them are SELECTs that never went through execute_insert() or db_execute(). Mark it from any step, as the init batch
// does: SQLITE_CORRUPT schedules a recovery and SQLITE_NOTADB a reset (the file is renamed to netdata-meta.bad) on the
// next start. One thread at a time writes the marker, outside the lock; once it is written no one tries again, and a
// failed write is retried by the next corrupt step but logged only once.
static void mark_database_to_recover_once(sqlite3_stmt *stmt, int rc)
{
    static SPINLOCK spinlock = SPINLOCK_INITIALIZER;
    static bool marked = false;
    static bool in_progress = false;
    static bool failure_logged = false;

    sqlite3 *database = sqlite3_db_handle(stmt);
    if (!is_metadata(database))
        return;

    // an in-memory metadata database has no file to recover
    const char *filename = sqlite3_db_filename(database, "main");
    if (!filename || !*filename)
        return;

    spinlock_lock(&spinlock);
    bool skip = marked || in_progress;
    if (!skip)
        in_progress = true;
    spinlock_unlock(&spinlock);

    if (skip)
        return;

    bool ok = mark_database_to_recover(stmt, database, rc);

    spinlock_lock(&spinlock);
    marked = ok;
    in_progress = false;
    bool log_failure = !ok && !failure_logged;
    if (log_failure)
        failure_logged = true;
    spinlock_unlock(&spinlock);

    if (ok)
        nd_log(NDLS_DAEMON, NDLP_ERR,
               "SQLite reported %s (rc=%d) on the metadata database; it will be %s on the next start",
               sqlite3_errstr(rc), rc, rc == SQLITE_CORRUPT ? "recovered" : "reset");
    else if (log_failure)
        nd_log(NDLS_DAEMON, NDLP_ERR,
               "SQLite reported %s (rc=%d) on the metadata database, but it could not be marked for %s",
               sqlite3_errstr(rc), rc, rc == SQLITE_CORRUPT ? "recovery" : "reset");
}

// a connection has one handler for all threads that use it
static __thread struct {
    sqlite_go_on_t go_on;
    void *data;
} asked = { 0 };

static int ask_whether_to_end(void *data __maybe_unused) {
    return asked.go_on && !asked.go_on(asked.data);
}

void sqlite_ask_while_running(sqlite_go_on_t go_on, void *data) {
    asked.go_on = go_on;
    asked.data = data;
}

void sqlite_let_statements_end(sqlite3 *database) {
    // less than a millisecond
    const int steps_of_sqlite = 10000;
    sqlite3_progress_handler(database, steps_of_sqlite, ask_whether_to_end, NULL);
}

SQLITE_API int sqlite3_step_monitored(sqlite3_stmt *stmt) {
    internal_fatal(!nd_thread_runs_sql(), "THIS THREAD CANNOT RUN SQL");

    int rc;
    int cnt = 0;

    while (cnt++ < SQL_MAX_RETRY) {
        rc = sqlite3_step(stmt);
        if (rc != SQLITE_BUSY && rc != SQLITE_LOCKED)
            break;
        sleep_usec(SQLITE_INSERT_DELAY * USEC_PER_MS);
    }

    // one count per call, from the final result: a retry that later succeeds is not a failed query,
    // and errors other than busy/locked are failures too
    if (rc == SQLITE_ROW)
        pulse_sqlite3_row_completed();
    else if (rc == SQLITE_DONE)
        pulse_sqlite3_query_completed(true, false, false);
    else if (rc != SQLITE_INTERRUPT) { // that one was wanted
        pulse_sqlite3_query_completed(false, rc == SQLITE_BUSY, rc == SQLITE_LOCKED);
        if (rc == SQLITE_CORRUPT || rc == SQLITE_NOTADB)
            mark_database_to_recover_once(stmt, rc);
    }

    return rc;
}

int execute_insert(sqlite3_stmt *res) {
    // sqlite3_step_monitored() marks a corrupt metadata database for recovery
    return sqlite3_step_monitored(res);
}

int configure_sqlite_database(sqlite3 *database, int target_version, const char *description)
{
    char buf[1024 + 1] = "";
    const char *list[2] = { buf, NULL };

    const char *def_auto_vacuum = "INCREMENTAL";
    const char *def_synchronous = "NORMAL";
    const char *def_journal_mode = "WAL";
    const char *def_temp_store = "MEMORY";
    long long def_cache_size = -2000;

    // https://www.sqlite.org/pragma.html#pragma_auto_vacuum
    // PRAGMA schema.auto_vacuum = 0 | NONE | 1 | FULL | 2 | INCREMENTAL;
    snprintfz(buf, sizeof(buf) - 1, "PRAGMA auto_vacuum=%s", def_auto_vacuum);
    if (inicfg_exists(&netdata_config, CONFIG_SECTION_SQLITE, "auto vacuum"))
        snprintfz(buf, sizeof(buf) - 1, "PRAGMA auto_vacuum=%s",inicfg_get(&netdata_config, CONFIG_SECTION_SQLITE, "auto vacuum", def_auto_vacuum));
    if (init_database_batch(database, list, description))
        return 1;

    // https://www.sqlite.org/pragma.html#pragma_synchronous
    // PRAGMA schema.synchronous = 0 | OFF | 1 | NORMAL | 2 | FULL | 3 | EXTRA;
    snprintfz(buf, sizeof(buf) - 1, "PRAGMA synchronous=%s", def_synchronous);
    if (inicfg_exists(&netdata_config, CONFIG_SECTION_SQLITE, "synchronous"))
        snprintfz(buf, sizeof(buf) - 1, "PRAGMA synchronous=%s", inicfg_get(&netdata_config, CONFIG_SECTION_SQLITE, "synchronous", def_synchronous));
    if (init_database_batch(database, list, description))
        return 1;

    // https://www.sqlite.org/pragma.html#pragma_journal_mode
    // PRAGMA schema.journal_mode = DELETE | TRUNCATE | PERSIST | MEMORY | WAL | OFF
    snprintfz(buf, sizeof(buf) - 1, "PRAGMA journal_mode=%s", def_journal_mode);
    if (inicfg_exists(&netdata_config, CONFIG_SECTION_SQLITE, "journal mode"))
        snprintfz(buf, sizeof(buf) - 1, "PRAGMA journal_mode=%s", inicfg_get(&netdata_config, CONFIG_SECTION_SQLITE, "journal mode", def_journal_mode));
    if (init_database_batch(database, list, description))
        return 1;

    // https://www.sqlite.org/pragma.html#pragma_temp_store
    // PRAGMA temp_store = 0 | DEFAULT | 1 | FILE | 2 | MEMORY;
    snprintfz(buf, sizeof(buf) - 1, "PRAGMA temp_store=%s", def_temp_store);
    if (inicfg_exists(&netdata_config, CONFIG_SECTION_SQLITE, "temp store"))
        snprintfz(buf, sizeof(buf) - 1, "PRAGMA temp_store=%s", inicfg_get(&netdata_config, CONFIG_SECTION_SQLITE, "temp store", def_temp_store));
    if (init_database_batch(database, list, description))
        return 1;

    // https://www.sqlite.org/pragma.html#pragma_journal_size_limit
    // PRAGMA schema.journal_size_limit = N ;
    snprintfz(buf, sizeof(buf) - 1, "PRAGMA journal_size_limit=%lld", def_journal_size_limit);
    if (inicfg_exists(&netdata_config, CONFIG_SECTION_SQLITE, "journal size limit")) {
        def_journal_size_limit = inicfg_get_number(&netdata_config, CONFIG_SECTION_SQLITE, "journal size limit", def_journal_size_limit);
        snprintfz(buf, sizeof(buf) - 1, "PRAGMA journal_size_limit=%lld", def_journal_size_limit);
    }
    if (init_database_batch(database, list, description))
        return 1;

    // https://www.sqlite.org/pragma.html#pragma_cache_size
    // PRAGMA schema.cache_size = pages;
    // PRAGMA schema.cache_size = -kibibytes;
    snprintfz(buf, sizeof(buf) - 1, "PRAGMA cache_size=%lld", def_cache_size);
    if (inicfg_exists(&netdata_config, CONFIG_SECTION_SQLITE, "cache size"))
        snprintfz(buf, sizeof(buf) - 1, "PRAGMA cache_size=%lld", inicfg_get_number(&netdata_config, CONFIG_SECTION_SQLITE, "cache size", def_cache_size));
    if (init_database_batch(database, list, description))
        return 1;

    snprintfz(buf, sizeof(buf) - 1, "PRAGMA user_version=%d", target_version);
    if (init_database_batch(database, list, description))
        return 1;

    snprintfz(buf, sizeof(buf) - 1, "PRAGMA optimize=0x10002");
    if (init_database_batch(database, list, description))
        return 1;

    return 0;
}

static void finalize_and_free_stmt_list(struct stmt_pool_s *stmt_list)
{
    if (!stmt_list)
        return;

    // count is bounded by prepare_statement(), which refuses to register past
    // MAX_PREPARED_THREAD_STATEMENTS instead of incrementing and dropping silently.
    for (int i = 0; i < stmt_list->count; i++) {
        if (!stmt_list->stmt[i])
            continue;
        int rc = sqlite3_finalize((sqlite3_stmt *)stmt_list->stmt[i]);
        if (unlikely(rc != SQLITE_OK))
            error_report("Failed to finalize statement, rc = %d", rc);
        stmt_list->stmt[i] = NULL;
    }
    freez(stmt_list->name);
    freez(stmt_list);
}

// This must be called when the thread terminates.
//
// There is deliberately NO sqlite_databases_closed check here - see rule 1 at the top of this file.
// The only gate is the cleanup lease, which is refused once a teardown has started; that decides
// whether we may FINALIZE, never who owns the pool (the JudyL lookup below decides that).
//
// An unlocked closed check used to be at the head of this function and was the double free: this
// thread read "not closed", waited for the lock, and then freed a pool that the teardown thread had
// already freed and removed.
//
// That teardown-side free no longer exists - finalize_all_prepared_sql_statements() now only
// reports and latches - so today nothing else frees a pool and the double free is structurally
// impossible. The lookup below is still the guard, and it is what keeps that true regardless of
// who might free one in future: the JudyL mapping, never the TLS pointer, decides what exists.
void finalize_self_prepared_sql_statements()
{
    // Once a teardown has started we must not finalize: the handles may be closing. Leave the pool
    // registered - the teardown walk runs after the gate, sees it and suppresses the teardown.
    if (!sqlite_lease_acquire_cleanup())
        return;

    // Ask the authority, not our TLS cache. The JudyL mapping is what decides a pool exists;
    // the TLS pointer is only a same-thread cache and may be stale. (It is not that someone else
    // freed the pool - nothing else frees one any more - it is that the cache is not the record.)
    struct stmt_pool_s *pool = NULL;
    spinlock_lock(&JudyL_thread_stmt_lock);
    Word_t thread_id = (Word_t)gettid_cached();
    Pvoid_t *Pvalue = JudyLGet(JudyL_thread_stmt_pool, thread_id, PJE0);
    if (Pvalue && *Pvalue) {
        pool = (struct stmt_pool_s *)*Pvalue;
        (void)JudyLDel(&JudyL_thread_stmt_pool, thread_id, PJE0);
    }
    spinlock_unlock(&JudyL_thread_stmt_lock);
    thread_stmt_pool = NULL;

    // Detached, so only this thread can reach it; the lease keeps the handles open until we are done.
    finalize_and_free_stmt_list(pool);

    sqlite_lease_release();
}

// Report any statement pool whose owner did not clean up, and suppress the teardown if there
// is one.
//
// In a correct shutdown this finds NOTHING: every pool owner either was joined before we got
// here (the ML TRAIN workers, via ml_stop_threads()) or ran
// finalize_self_prepared_sql_statements() itself (HEALTH, and the main thread just above). So the
// normal path walks an empty array and changes nothing.
//
// If it DOES find a pool, we cannot safely finalize it. We would be finalizing statements
// that a thread may still hold cached, and rule 4 forbids clearing that thread's slot, so
// there would be no way to stop it reusing freed memory. We cannot tell from here whether
// that owner is alive or merely sloppy, so we take the safe reading: warn, latch, and leak.
//
// That check is deliberately structural rather than a list of known owners. The liveness test
// in daemon-shutdown.c knows about HEALTH specifically; this one catches ANY future pool owner
// that is neither joined before teardown nor runs its own cleanup, without needing to be told
// about it.
void finalize_all_prepared_sql_statements()
{
    spinlock_lock(&JudyL_thread_stmt_lock);
    bool first_then_next = true;
    Pvoid_t *Pvalue = NULL;
    Word_t thread_id = 0;
    if (JudyL_thread_stmt_pool) {
        while ((Pvalue = JudyLFirstThenNext(JudyL_thread_stmt_pool, &thread_id, &first_then_next))) {
            struct stmt_pool_s *local_stmt_pool = (struct stmt_pool_s *) *Pvalue;
            if (!local_stmt_pool)
                continue;
            nd_log_daemon(
                NDLP_WARNING,
                "SQL: Pending SQL statements for thread %lu (%s), make sure thread does a proper cleanup",
                thread_id,
                local_stmt_pool->name);

            // Do NOT finalize or free it: see the note above. The pool and its statements are
            // leaked on purpose and the whole teardown is suppressed.
            sqlite_mark_teardown_unsafe(
                "a thread left cached SQL statements registered, so it may still be using them");
        }
    }
    spinlock_unlock(&JudyL_thread_stmt_lock);
}

static void init_thread_stmt_pool(void) {
    thread_stmt_pool = (struct stmt_pool_s *)mallocz(sizeof(struct stmt_pool_s));
    if (!thread_stmt_pool)
        fatal("Failed to allocate memory for statement pool");

    thread_stmt_pool->count = 0;
    thread_stmt_pool->overflow_reported = false;
    thread_stmt_pool->thread_id = gettid_cached();
    thread_stmt_pool->name = strdupz(nd_thread_tag());
    memset(thread_stmt_pool->stmt, 0, sizeof(void *) * MAX_PREPARED_THREAD_STATEMENTS);

    // Add it to the JudyL array
    spinlock_lock(&JudyL_thread_stmt_lock);
    Pvoid_t *Pvalue = JudyLIns(&JudyL_thread_stmt_pool, (Word_t)thread_stmt_pool->thread_id, PJE0);
    if (!Pvalue || Pvalue == PJERR)
        fatal("Failed to allocate memory for JudyL thread statement pool");
    struct stmt_pool_s *old_pool = *Pvalue;
    fatal_assert(old_pool == NULL);
    *Pvalue = thread_stmt_pool;
    spinlock_unlock(&JudyL_thread_stmt_lock);
}

int simple_prepare_statement(sqlite3 *database, const char *query, sqlite3_stmt **statement)
{
    if (!sqlite_lease_acquire_database())
        return SQLITE_MISUSE;

    int rc = sqlite3_prepare_v2(database, query, -1, statement, 0);
    sqlite_lease_release();
    return rc;
}

int prepare_statement(sqlite3 *database, const char *query, sqlite3_stmt **statement)
{
    if (!sqlite_lease_acquire_database())
        return SQLITE_MISUSE;

    int rc = sqlite3_prepare_v2(database, query, -1, statement, 0);
    if (rc == SQLITE_OK) {
        if (!thread_stmt_pool)
            init_thread_stmt_pool();

        // Register the statement, before the lease is released, so shutdown can account for it.
        // count is only touched by this thread, the pool's owner, so no atomic is needed.
        //
        // Do NOT increment past the limit: the old code incremented unconditionally and
        // dropped the statement silently once the array was full, so those statements were
        // never finalized and were exactly what left a zombie connection behind at
        // sqlite3_close_v2(). Refuse loudly instead - it is a real limit being hit, and the
        // caller keeps a usable statement either way.
        if (thread_stmt_pool->count < MAX_PREPARED_THREAD_STATEMENTS)
            thread_stmt_pool->stmt[thread_stmt_pool->count++] = *statement;
        else if (!thread_stmt_pool->overflow_reported) {
            // Report ONCE per thread, not per call: a full pool would otherwise log on every prepare.
            thread_stmt_pool->overflow_reported = true;
            error_report(
                "SQL: thread %s exhausted its %d cached statement slots; further statements on this "
                "thread will not be finalized at shutdown",
                thread_stmt_pool->name,
                MAX_PREPARED_THREAD_STATEMENTS);
        }
    }
    sqlite_lease_release();
    return rc;
}

static __thread SQLITE_INIT_FAILURE sqlite_init_failure_last;

void sqlite_init_failure_clear(void)
{
    memset(&sqlite_init_failure_last, 0, sizeof(sqlite_init_failure_last));
}

void sqlite_init_failure_record(sqlite3 *database, const char *stage, const char *statement, int rc)
{
    SQLITE_INIT_FAILURE *f = &sqlite_init_failure_last;
    memset(f, 0, sizeof(*f));
    f->stage = stage;
    f->rc = rc;
    // the connection's codes describe the call that just failed, as long as nothing else used it since
    f->extended_rc = database ? sqlite3_extended_errcode(database) : rc;

    // the returned code is authoritative; if the connection reports another error, it is not about this call
    if ((f->extended_rc & 0xff) != (rc & 0xff))
        f->extended_rc = rc;

    // SQLite updates the OS error only on CANTOPEN and IOERR; for any other code it belongs to an earlier failure
    if (database && ((rc & 0xff) == SQLITE_CANTOPEN || (rc & 0xff) == SQLITE_IOERR))
        f->os_errno = sqlite3_system_errno(database);
    if (statement)
        strncpyz(f->statement, statement, sizeof(f->statement) - 1);
}

void sqlite_init_failure_get(SQLITE_INIT_FAILURE *dst)
{
    *dst = sqlite_init_failure_last;
}

void sqlite_init_failure_format(const SQLITE_INIT_FAILURE *f, char *dst, size_t dst_size)
{
    if (!f->stage) {
        strncpyz(dst, "no SQLite error recorded", dst_size - 1);
        return;
    }

    // SQLITE_CORRUPT asks the next start to recover the database, SQLITE_NOTADB to move it aside and start empty
    bool reset = (f->rc & 0xff) == SQLITE_NOTADB;
    const char *recovery = "";
    if (f->recovery == SQLITE_INIT_RECOVERY_REQUESTED)
        recovery = reset ? "; reset requested for the next start" : "; recovery requested for the next start";
    else if (f->recovery == SQLITE_INIT_RECOVERY_NOT_MARKED)
        recovery = reset ? "; reset could not be requested" : "; recovery could not be requested";

#if defined(OS_WINDOWS)
    // SQLite uses its Win32 VFS here, so the OS error is a GetLastError() code
    const char *os_error_label = "Windows error";
#else
    const char *os_error_label = "OS errno";
#endif

    snprintfz(dst, dst_size - 1, "%s%s%s failed: SQLite rc %d, extended %d (%s), %s %d%s",
              f->stage, *f->statement ? " " : "", f->statement,
              f->rc, f->extended_rc, sqlite3_errstr(f->extended_rc), os_error_label, f->os_errno, recovery);
}

// A statement id that is safe to report: the PRAGMA name, or the index in the batch.
static void init_statement_id(char *dst, size_t dst_size, const char *sql, int index)
{
    if (strncasecmp(sql, "PRAGMA ", 7) == 0) {
        const char *s = sql + 7;
        size_t len = strspn(s, "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_.");
        if (len && len + 8 < dst_size) {
            snprintfz(dst, dst_size - 1, "PRAGMA %.*s", (int)len, s);
            return;
        }
    }
    snprintfz(dst, dst_size - 1, "#%d", index);
}

// alerts.db is opened again and again when the disk is full, which would fill the log
static bool is_init_failure_new(const char *description)
{
    static __thread const char *last_description = NULL;
    static __thread time_t last_time = 0;

    time_t now = now_monotonic_sec();
    if (last_description == description && now - last_time < 60)
        return false;

    last_description = description;
    last_time = now;
    return true;
}

int init_database_batch(sqlite3 *database, const char *batch[], const char *description)
{
    int rc;
    char *err_msg = NULL;
    for (int i = 0; batch[i]; i++) {
        rc = sqlite3_exec_monitored(database, batch[i], 0, 0, &err_msg);
        if (rc != SQLITE_OK) {
            char statement[sizeof(sqlite_init_failure_last.statement)];
            init_statement_id(statement, sizeof(statement), batch[i], i);
            sqlite_init_failure_record(database, description, statement, rc);

            if (is_init_failure_new(description)) {
                error_report("SQLite error during database initialization, rc = %d (%s)", rc, err_msg);
                error_report("SQLite failed statement %s", batch[i]);
            }
            sqlite3_free(err_msg);
            if (SQLITE_CORRUPT == rc || SQLITE_NOTADB == rc) {
                bool marked = mark_database_to_recover(NULL, database, rc);
                if (database == db_meta)
                    sqlite_init_failure_last.recovery =
                        marked ? SQLITE_INIT_RECOVERY_REQUESTED : SQLITE_INIT_RECOVERY_NOT_MARKED;
                if (marked)
                    error_report("Database is corrupted will attempt to fix");
                return SQLITE_CORRUPT;
            }
            return 1;
        }
    }
    return 0;
}

// Return 0 OK
// Return 1 Failed
// sqlite_rc - if not NULL, it will be set to the return code of the sqlite3_exec_monitored call
int db_execute(sqlite3 *db, const char *cmd, int *sqlite_rc)
{
    int rc;
    int cnt = 0;

    if (unlikely(!db))
        return 1;

    while (cnt < SQL_MAX_RETRY) {
        char *err_msg = NULL;
        rc = sqlite3_exec_monitored(db, cmd, 0, 0, &err_msg);
        if (likely(rc == SQLITE_OK))
            break;

        ++cnt;
        nd_log_daemon(NDLP_WARNING, "Failed to execute '%s', rc = %d (%s) -- attempt %d", cmd, rc, err_msg ? err_msg : "unknown", cnt);
        if (err_msg) {
            sqlite3_free(err_msg);
        }

        if (likely(rc == SQLITE_BUSY || rc == SQLITE_LOCKED)) {
            sleep_usec(SQLITE_INSERT_DELAY * USEC_PER_MS);
            continue;
        }

        if (rc == SQLITE_CORRUPT)
            mark_database_to_recover(NULL, db, rc);
        break;
    }
    if (sqlite_rc)
        *sqlite_rc = rc;

    return (rc != SQLITE_OK);
}

// Utils
int bind_text_null(sqlite3_stmt *res, int position, const char *text, bool can_be_null)
{
    if (likely(text))
        return sqlite3_bind_text(res, position, text, -1, SQLITE_STATIC);
    if (!can_be_null)
        return 1;
    return sqlite3_bind_null(res, position);
}

#define SQL_DROP_TABLE "DROP table %s"

void sql_drop_table(const char *table)
{
    if (!table)
        return;

    char wstr[255];
    snprintfz(wstr, sizeof(wstr) - 1, SQL_DROP_TABLE, table);

    int rc = sqlite3_exec_monitored(db_meta, wstr, 0, 0, NULL);
    if (rc != SQLITE_OK) {
        error_report("DES SQLite error during drop table operation for %s, rc = %d", table, rc);
    }
}

int sqlite_get_pragma_value(sqlite3 *database, const char *sql)
{
    sqlite3_stmt *res = NULL;
    int result = -1;
    if (PREPARE_STATEMENT(database, sql, &res)) {
        if (likely(sqlite3_step_monitored(res) == SQLITE_ROW))
            result = sqlite3_column_int(res, 0);
        SQLITE_FINALIZE(res);
    }
    return result;
}

int get_free_page_count(sqlite3 *database)
{
    return sqlite_get_pragma_value(database, "PRAGMA freelist_count");
}

int get_database_page_count(sqlite3 *database)
{
    return sqlite_get_pragma_value(database, "PRAGMA page_count");
}

uint64_t sqlite_get_db_space(sqlite3 *db)
{
    if (!db)
        return 0;

    uint64_t page_size = (uint64_t) sqlite_get_pragma_value(db, "PRAGMA page_size");
    uint64_t page_count = (uint64_t) sqlite_get_pragma_value(db, "PRAGMA page_count");

    return page_size * page_count;
}

/*
 * Close the sqlite database
 */

// Statements can still be attached, and web threads can still step them: they are only bounded by
// service_wait_exit(). That is safe:
//  - sqlite3_close_v2() on a busy connection frees nothing. The real close comes with its last statement.
//  - The shared handles are serialized, so the deferred close cannot race a step.
//  - Nobody can start new work afterwards: the leases are refused, and the caller NULLs its global.
// Known gap: db_execute() / sqlite3_exec_monitored() take no lease.
void sql_close_database(sqlite3 *database, const char *database_name)
{
    int rc;
    if (unlikely(!database))
        return;

    (void)db_execute(database, "PRAGMA optimize", NULL);

    netdata_log_info("%s: Closing sqlite database", database_name);

#ifdef NETDATA_DEV_MODE
    int t_count_used = 0, t_count_hit = 0, t_count_miss = 0, t_count_full = 0, dummy;
    (void) sqlite3_db_status(database, SQLITE_DBSTATUS_LOOKASIDE_USED, &dummy, &t_count_used, 0);
    (void) sqlite3_db_status(database, SQLITE_DBSTATUS_LOOKASIDE_HIT, &dummy,&t_count_hit, 0);
    (void) sqlite3_db_status(database, SQLITE_DBSTATUS_LOOKASIDE_MISS_SIZE, &dummy,&t_count_miss, 0);
    (void) sqlite3_db_status(database, SQLITE_DBSTATUS_LOOKASIDE_MISS_FULL, &dummy,&t_count_full, 0);

    netdata_log_info("%s: Database lookaside allocation statistics: Used slots %d, Hit %d, Misses due to small slot size %d, Misses due to slots full %d", database_name,
                     t_count_used,t_count_hit, t_count_miss, t_count_full);

    (void) sqlite3_db_release_memory(database);
#endif

    rc = sqlite3_close_v2(database);
    if (unlikely(rc != SQLITE_OK))
        error_report("%s: Error while closing the sqlite database: rc %d, error \"%s\"", database_name, rc, sqlite3_errstr(rc));

    // NOTE: the caller's handle is NOT cleared here - this parameter is by value. Callers
    // that keep a global (db_meta, db_context_meta, ml_db) must NULL it themselves, and they
    // do; see sqlite_close_databases() and ml_fini().
}

extern sqlite3 *db_context_meta;

void sql_close_thread_db_safe(sqlite3 **database)
{
    (void) sqlite3_close_v2(*database);
    *database = NULL;
}

void sqlite_close_databases(void)
{
    // In case we have statements in the main thread (we should not).
    // This is the main thread's own pool, so it is safe regardless of the latch below.
    finalize_self_prepared_sql_statements();

    // Refuse new work from this point, whether or not we go on to destroy anything.
    __atomic_store_n(&sqlite_databases_closed, true, __ATOMIC_RELEASE);

    // Stop admitting leases and wait for the admitted ones (prepares, statement cleanups) to leave SQLite.
    // When the teardown is already suppressed nothing below is destroyed, so waiting would only spend the
    // shutdown watchdog's budget.
    netdata_mutex_lock(&sqlite_lifetime_mutex);
    sqlite_teardown_gate = true;
    bool drained = sqlite_teardown_is_unsafe() || sqlite_leases_drain_locked(SQLITE_LEASE_DRAIN_TIMEOUT_UT);
    size_t pending = sqlite_leases;
    netdata_mutex_unlock(&sqlite_lifetime_mutex);

    if (!drained) {
        nd_log_daemon(NDLP_WARNING, "SQL: %zu SQLite operation(s) still running after %llu s", pending,
                      (unsigned long long)(SQLITE_LEASE_DRAIN_TIMEOUT_UT / USEC_PER_SEC));
        sqlite_mark_teardown_unsafe("a SQLite prepare or statement cleanup did not finish");
    }

    // Always run the diagnostic walk, even when teardown is already suppressed. It is the only
    // thing that NAMES the thread that failed to clean up, and it is precisely when the
    // teardown is being suppressed that a triage pass needs that name. It frees nothing, so it
    // is safe to run on any path; it latches if it finds a pool.
    finalize_all_prepared_sql_statements();

    if (sqlite_teardown_is_unsafe()) {
        // Someone may still be inside SQLite with these handles. Finalizing their statements or
        // closing the connections underneath them is a use-after-free; leaking is not.
        //
        // The databases keep an un-checkpointed WAL, which SQLite replays on the next open. The
        // process is exiting, so nothing in it observes the difference. PRAGMA optimize is also
        // skipped, since it lives in sql_close_database().
        nd_log_daemon(
            NDLP_WARNING,
            "SQL: skipping statement finalization and the METADATA/CONTEXT database closes - "
            "SQLite teardown is not safe on this shutdown path");
        return;
    }

    sql_close_database(db_context_meta, "CONTEXT");
    db_context_meta = NULL;
    sql_close_database(db_meta, "METADATA");
    db_meta = NULL;
}

uint64_t get_total_database_space(void)
{
    return 0;

/*
    if (!new_dbengine_defaults)
        return 0;

    uint64_t database_space = sqlite_get_meta_space() + sqlite_get_context_space();
#ifdef ENABLE_ML
    database_space +=  sqlite_get_ml_space();
#endif
    return database_space;
*/
}

#define SQLITE_HEAP_HARD_LIMIT (256 * 1024 * 1024)
#define SQLITE_HEAP_SOFT_LIMIT (32 * 1024 * 1024)

int sqlite_library_init(void)
{
#ifndef ENABLE_BUNDLED_SQLITE
    // The bundled SQLite is serialized, and closing the databases at shutdown relies on that.
    // A system library can be built in another threading mode.
    if (sqlite3_threadsafe() != 1) {
        nd_log_daemon(NDLP_ERR, "SQLITE: the system library is not built with SQLITE_THREADSAFE=1");
        return 1;
    }
#endif

    netdata_mutex_lock(&sqlite_lifetime_mutex);
    int rc = sqlite3_initialize();
    netdata_mutex_unlock(&sqlite_lifetime_mutex);

    // Outside the lifetime mutex: it guards only flags and the lease counter.
    if (rc == SQLITE_OK) {

        (void )sqlite3_hard_heap_limit64(SQLITE_HEAP_HARD_LIMIT);
        int64_t hard_limit_bytes = sqlite3_hard_heap_limit64(-1);

        (void) sqlite3_soft_heap_limit64(SQLITE_HEAP_SOFT_LIMIT);
        int64_t soft_limit_bytes = sqlite3_soft_heap_limit64(-1);

        char sqlite_hard_limit_mb[32];
        size_snprintf_bytes(sqlite_hard_limit_mb, sizeof(sqlite_hard_limit_mb), hard_limit_bytes);

        char sqlite_soft_limit_mb[32];
        size_snprintf_bytes(sqlite_soft_limit_mb, sizeof(sqlite_soft_limit_mb), soft_limit_bytes);

        nd_log_daemon(
            NDLP_INFO, "SQLITE: heap memory hard limit %s, soft limit %s", sqlite_hard_limit_mb, sqlite_soft_limit_mb);
    }

    netdata_mutex_lock(&sqlite_lifetime_mutex);
    __atomic_store_n(&sqlite_databases_closed, false, __ATOMIC_RELEASE);
    // Re-arm the latch. It is about threads that were still running during a previous shutdown,
    // and those are gone by the time we re-initialize (only the -W unittest drivers do that).
    __atomic_store_n(&sqlite_teardown_unsafe, false, __ATOMIC_RELEASE);
    __atomic_store_n(&sqlite_teardown_unsafe_first_reason, NULL, __ATOMIC_RELEASE);
    sqlite_teardown_gate = false;
    netdata_mutex_unlock(&sqlite_lifetime_mutex);

    return (SQLITE_OK != rc);
}

// --------------------------------------------------------------------------------------------------------------------
// Regression test for the global stall: a statement that holds one connection's mutex for a long time must delay
// only that connection's users. Before the lifetime leases, a prepare waiting on that connection held a
// process-wide spinlock, so prepares on every other database and the thread-exit statement cleanup (the ML
// threads' path at shutdown) waited too - until the 3600s deadlock detector, or the shutdown watchdog, fired.

// Only a hang guard for a broken implementation: the pass conditions compare against the holder's recorded
// release, so this just has to outlast the handshake and the measurements on the slowest (sanitizer) runner.
#define SQLITE_LEASE_TEST_MAX_HOLD_UT (60 * USEC_PER_SEC)

struct sqlite_lease_test_op {
    usec_t started_ut;
    usec_t finished_ut;
    int rc;
    bool ok;
};

struct sqlite_lease_test {
    pid_t blocked_tid;                     // the waiting worker, published before it prepares
    bool blocked_leased;                   // set by the lease hook on the waiting worker's own acquisition
    sqlite3 *busy_db;
    sqlite3 *other_db;
    bool holding;
    bool release;                          // set by the test when it is done measuring
    usec_t released_ut;                    // when the holder actually let go of the busy connection
    struct sqlite_lease_test_op blocked;   // the prepare that waits for the busy connection
    struct sqlite_lease_test_op cleanup;   // pooled prepare + thread-exit cleanup on the other database
};

static void sqlite_lease_test_holder(void *arg)
{
    struct sqlite_lease_test *t = arg;
    // Stand-in for a slow statement: SQLite holds this mutex for the whole of a sqlite3_step(). It is held until
    // the test has measured everything, so "finished before the release" is the pass condition, not a time limit.
    // The cap only keeps a broken implementation from hanging the test.
    sqlite3_mutex_enter(sqlite3_db_mutex(t->busy_db));
    __atomic_store_n(&t->holding, true, __ATOMIC_RELEASE);
    usec_t started = now_monotonic_usec();
    while (!__atomic_load_n(&t->release, __ATOMIC_ACQUIRE) &&
           now_monotonic_usec() - started < SQLITE_LEASE_TEST_MAX_HOLD_UT)
        sleep_usec(1 * USEC_PER_MS);
    __atomic_store_n(&t->released_ut, now_monotonic_usec(), __ATOMIC_RELEASE);
    sqlite3_mutex_leave(sqlite3_db_mutex(t->busy_db));
}

static struct sqlite_lease_test *sqlite_lease_test_running = NULL;

// Runs on whichever thread just took a database lease; only the waiting worker's own acquisition counts.
static void sqlite_lease_test_hook(void)
{
    struct sqlite_lease_test *t = __atomic_load_n(&sqlite_lease_test_running, __ATOMIC_ACQUIRE);
    if (t && gettid_cached() == __atomic_load_n(&t->blocked_tid, __ATOMIC_ACQUIRE))
        __atomic_store_n(&t->blocked_leased, true, __ATOMIC_RELEASE);
}

static void sqlite_lease_test_blocked_prepare(void *arg)
{
    struct sqlite_lease_test *t = arg;
    sqlite3_stmt *res = NULL;
    // Waits for the busy connection, as the ACLK worker did behind the slow health query.
    __atomic_store_n(&t->blocked_tid, gettid_cached(), __ATOMIC_RELEASE);
    __atomic_store_n(&t->blocked.started_ut, now_monotonic_usec(), __ATOMIC_RELEASE);
    t->blocked.rc = simple_prepare_statement(t->busy_db, "SELECT 1", &res);
    __atomic_store_n(&t->blocked.finished_ut, now_monotonic_usec(), __ATOMIC_RELEASE);
    t->blocked.ok = t->blocked.rc == SQLITE_OK;
    if (res)
        sqlite3_finalize(res);
}

static void sqlite_lease_test_pooled_cleanup(void *arg)
{
    struct sqlite_lease_test *t = arg;
    sqlite3_stmt *res = NULL;
    // A pooled prepare and the thread-exit cleanup, as an ML thread does when it stops.
    t->cleanup.started_ut = now_monotonic_usec();
    t->cleanup.rc = prepare_statement(t->other_db, "SELECT 2", &res);
    bool registered = t->cleanup.rc == SQLITE_OK && thread_stmt_pool && thread_stmt_pool->count == 1;
    finalize_self_prepared_sql_statements();
    t->cleanup.finished_ut = now_monotonic_usec();

    // The JudyL mapping, not the TLS cache, is the authority on whether the pool still exists.
    spinlock_lock(&JudyL_thread_stmt_lock);
    Pvoid_t *Pvalue = JudyLGet(JudyL_thread_stmt_pool, (Word_t)gettid_cached(), PJE0);
    bool removed = !Pvalue || !*Pvalue;
    spinlock_unlock(&JudyL_thread_stmt_lock);

    t->cleanup.ok = registered && removed;
}

static size_t sqlite_lease_test_leases(void)
{
    netdata_mutex_lock(&sqlite_lifetime_mutex);
    size_t leases = sqlite_leases;
    netdata_mutex_unlock(&sqlite_lifetime_mutex);
    return leases;
}

// Judged after the holder and the blocked worker are joined, so every timestamp is final: the operation must have
// started while the blocked prepare was waiting and finished before the busy connection was released.
static bool sqlite_lease_test_while_busy(struct sqlite_lease_test *t, usec_t started_ut, usec_t finished_ut)
{
    return t->blocked.started_ut && t->blocked.started_ut < started_ut && finished_ut < t->released_ut;
}

// Unit tests: open an in-memory database with double-quoted string literals disabled, as on an SQLite built
// with SQLITE_DQS=0, and load the test's fixture. Returns NULL (after logging) if any step fails.
sqlite3 *sqlite_unittest_open_without_dqs(const char *test_name, const char *fixture_sql)
{
    sqlite3 *database = NULL;
    const char *failed = NULL;
    const char *detail = "";
    int dqs_dml = -1, dqs_ddl = -1;

    if (sqlite3_open(":memory:", &database) != SQLITE_OK)
        failed = "cannot open an in-memory database";
    else if (
        sqlite3_db_config(database, SQLITE_DBCONFIG_DQS_DML, 0, &dqs_dml) != SQLITE_OK ||
        sqlite3_db_config(database, SQLITE_DBCONFIG_DQS_DDL, 0, &dqs_ddl) != SQLITE_OK || dqs_dml || dqs_ddl)
        failed = "cannot disable double-quoted string literals";
    else if (sqlite3_exec(database, fixture_sql, NULL, NULL, NULL) != SQLITE_OK) {
        failed = "cannot create the fixture: ";
        detail = sqlite3_errmsg(database);
    }

    if (failed) {
        fprintf(stderr, "%s: %s%s\n", test_name, failed, detail);
        sqlite3_close_v2(database);
        return NULL;
    }
    return database;
}

int sqlite_lease_unittest(void)
{
    fprintf(stderr, "%s() running...\n", __FUNCTION__);

    int errors = 0;
    size_t baseline_leases = sqlite_lease_test_leases();
    struct sqlite_lease_test t = { 0 };
    if (sqlite3_open(":memory:", &t.busy_db) != SQLITE_OK || sqlite3_open(":memory:", &t.other_db) != SQLITE_OK) {
        fprintf(stderr, "SQLITE LEASE TEST: cannot open the test databases\n");
        sqlite3_close_v2(t.busy_db);
        sqlite3_close_v2(t.other_db);
        return 1;
    }

    ND_THREAD *holder = nd_thread_create("SQLTEST_HOLD", NETDATA_THREAD_OPTION_DONT_LOG, sqlite_lease_test_holder, &t);
    if (!holder) {
        fprintf(stderr, "SQLITE LEASE TEST: cannot create the holder thread\n");
        sqlite3_close_v2(t.busy_db);
        sqlite3_close_v2(t.other_db);
        return 1;
    }
    for (int i = 0; i < 5000 && !__atomic_load_n(&t.holding, __ATOMIC_ACQUIRE); i++)
        sleep_usec(1 * USEC_PER_MS);
    if (!__atomic_load_n(&t.holding, __ATOMIC_ACQUIRE)) {
        fprintf(stderr, "SQLITE LEASE TEST: the holder thread did not take the busy connection within 5 s\n");
        __atomic_store_n(&t.release, true, __ATOMIC_RELEASE);
        nd_thread_join(holder);
        sqlite3_close_v2(t.busy_db);
        sqlite3_close_v2(t.other_db);
        return 1;
    }

    __atomic_store_n(&sqlite_lease_test_running, &t, __ATOMIC_RELEASE);
    __atomic_store_n(&sqlite_lease_acquired_test_hook, sqlite_lease_test_hook, __ATOMIC_RELEASE);
    ND_THREAD *blocked =
        nd_thread_create("SQLTEST_WAIT", NETDATA_THREAD_OPTION_DONT_LOG, sqlite_lease_test_blocked_prepare, &t);
    if (!blocked) {
        fprintf(stderr, "SQLITE LEASE TEST: cannot create the waiting thread\n");
        __atomic_store_n(&sqlite_lease_acquired_test_hook, NULL, __ATOMIC_RELEASE);
        __atomic_store_n(&sqlite_lease_test_running, NULL, __ATOMIC_RELEASE);
        __atomic_store_n(&t.release, true, __ATOMIC_RELEASE);
        nd_thread_join(holder);
        sqlite3_close_v2(t.busy_db);
        sqlite3_close_v2(t.other_db);
        return 1;
    }

    // Handshake: wait until the waiting worker itself holds its database lease. The lease is taken immediately
    // before sqlite3_prepare_v2(), so from here it is entering, or already waiting inside, the prepare. The margin
    // makes it all but certain that it is waiting by the time we measure; it is not proof - SQLite exposes no
    // "a thread is waiting on this mutex" signal. Check 3 proves that the prepare did wait for the release.
    for (int i = 0; i < 5000 && !__atomic_load_n(&t.blocked_leased, __ATOMIC_ACQUIRE); i++)
        sleep_usec(1 * USEC_PER_MS);
    bool handshake = __atomic_load_n(&t.blocked_leased, __ATOMIC_ACQUIRE);
    sleep_usec(200 * USEC_PER_MS);

    // 1. A prepare on an unrelated database must not wait for the busy one.
    sqlite3_stmt *res = NULL;
    usec_t started = now_monotonic_usec();
    int rc = simple_prepare_statement(t.other_db, "SELECT 1", &res);
    usec_t finished = now_monotonic_usec();
    if (res)
        sqlite3_finalize(res);

    // 2. A pooled prepare followed by the thread-exit statement cleanup must not wait for it either.
    ND_THREAD *cleanup =
        nd_thread_create("SQLTEST_CLEAN", NETDATA_THREAD_OPTION_DONT_LOG, sqlite_lease_test_pooled_cleanup, &t);
    if (cleanup)
        nd_thread_join(cleanup);

    // Only now let the busy connection go.
    __atomic_store_n(&t.release, true, __ATOMIC_RELEASE);
    nd_thread_join(blocked);
    nd_thread_join(holder);
    __atomic_store_n(&sqlite_lease_acquired_test_hook, NULL, __ATOMIC_RELEASE);
    __atomic_store_n(&sqlite_lease_test_running, NULL, __ATOMIC_RELEASE);

    fprintf(stderr, "SQLITE LEASE TEST: the waiting worker held its database lease before the measurements: %s\n",
            handshake ? "OK" : "FAILED");
    errors += !handshake;

    bool while_busy = sqlite_lease_test_while_busy(&t, started, finished);
    bool ok = rc == SQLITE_OK && while_busy;
    fprintf(stderr, "SQLITE LEASE TEST: prepare on another database while one is busy: rc %d, %llu ms%s: %s\n",
            rc, (unsigned long long)((finished - started) / USEC_PER_MS),
            while_busy ? "" : " (did not complete while the other database was busy)", ok ? "OK" : "FAILED");
    errors += !ok;

    while_busy = cleanup && sqlite_lease_test_while_busy(&t, t.cleanup.started_ut, t.cleanup.finished_ut);
    ok = cleanup && t.cleanup.ok && while_busy;
    fprintf(stderr, "SQLITE LEASE TEST: thread-exit statement cleanup while a database is busy: rc %d, %llu ms%s: %s\n",
            t.cleanup.rc,
            cleanup ? (unsigned long long)((t.cleanup.finished_ut - t.cleanup.started_ut) / USEC_PER_MS) : 0ULL,
            !cleanup ? " (thread not created)" :
            while_busy ? "" : " (did not complete while the other database was busy)",
            ok ? "OK" : "FAILED");
    errors += !ok;

    // 3. The prepare that waited for the busy connection completes once it is released, and it really waited.
    ok = t.blocked.ok && t.blocked.finished_ut >= t.released_ut;
    fprintf(stderr, "SQLITE LEASE TEST: prepare on the busy database returned rc %d %s the release: %s\n",
            t.blocked.rc, t.blocked.finished_ut >= t.released_ut ? "after" : "BEFORE", ok ? "OK" : "FAILED");
    errors += !ok;

    // 4. No lease is left behind.
    size_t leases = sqlite_lease_test_leases();
    ok = leases == baseline_leases;
    fprintf(stderr, "SQLITE LEASE TEST: active leases after the test: %zu (before: %zu): %s\n",
            leases, baseline_leases, ok ? "OK" : "FAILED");
    errors += !ok;

    sqlite3_close_v2(t.busy_db);
    sqlite3_close_v2(t.other_db);
    fprintf(stderr, "SQLITE LEASE TEST: %s\n", errors ? "FAILED" : "OK");
    return errors ? 1 : 0;
}

// --------------------------------------------------------------------------------------------------------------------
// Teardown gate: sqlite_close_databases() must refuse new leases and wait for the admitted ones. This runs the real
// teardown, so it MUST be the last SQLite work of its process: the end of -W unittest, or -W sqlite-lease-test.

struct sqlite_teardown_test {
    bool holding;
    bool done;             // set by the test once the teardown call returned: stop waiting for the gate
    bool refused;          // the leases tried once the gate was up were all refused
    usec_t released_ut;    // when the holder let go of its lease
};

static bool sqlite_teardown_test_gate_is_set(void)
{
    netdata_mutex_lock(&sqlite_lifetime_mutex);
    bool set = sqlite_teardown_gate;
    netdata_mutex_unlock(&sqlite_lifetime_mutex);
    return set;
}

// Waits until the gate is set by the teardown running on the main thread. Returns false when the teardown returned
// without setting it, or on the hang guard.
static bool sqlite_teardown_test_wait_gate(struct sqlite_teardown_test *t)
{
    usec_t started = now_monotonic_usec();
    while (!sqlite_teardown_test_gate_is_set()) {
        if (__atomic_load_n(&t->done, __ATOMIC_ACQUIRE) ||
            now_monotonic_usec() - started >= SQLITE_LEASE_TEST_MAX_HOLD_UT)
            return false;
        sleep_usec(1 * USEC_PER_MS);
    }
    return true;
}

// Lets go of the held lease a little after the gate went up, so the drain demonstrably waited for it.
static void sqlite_teardown_test_release(struct sqlite_teardown_test *t)
{
    sleep_usec(100 * USEC_PER_MS);
    __atomic_store_n(&t->released_ut, now_monotonic_usec(), __ATOMIC_RELEASE);
    sqlite_lease_release();
}

// Holds a database lease across the start of sqlite_close_databases().
static void sqlite_teardown_test_database_holder(void *arg)
{
    struct sqlite_teardown_test *t = arg;
    if (!sqlite_lease_acquire_database())
        return;
    __atomic_store_n(&t->holding, true, __ATOMIC_RELEASE);

    bool gate = sqlite_teardown_test_wait_gate(t);
    bool database = sqlite_lease_acquire_database();
    if (database)
        sqlite_lease_release();
    bool cleanup = sqlite_lease_acquire_cleanup();
    if (cleanup)
        sqlite_lease_release();
    __atomic_store_n(&t->refused, gate && !database && !cleanup, __ATOMIC_RELEASE);

    sqlite_teardown_test_release(t);
}

// Starts a holder thread and waits until it holds its lease. Returns NULL when it could not take one.
static ND_THREAD *sqlite_teardown_test_start(const char *tag, void (*holder)(void *), struct sqlite_teardown_test *t)
{
    ND_THREAD *thread = nd_thread_create(tag, NETDATA_THREAD_OPTION_DONT_LOG, holder, t);
    if (!thread)
        return NULL;

    usec_t started = now_monotonic_usec();
    while (!__atomic_load_n(&t->holding, __ATOMIC_ACQUIRE) &&
           now_monotonic_usec() - started < 5 * USEC_PER_SEC)
        sleep_usec(1 * USEC_PER_MS);

    if (!__atomic_load_n(&t->holding, __ATOMIC_ACQUIRE)) {
        nd_thread_join(thread);
        return NULL;
    }
    return thread;
}

int sqlite_lease_teardown_unittest(void)
{
    fprintf(stderr, "%s() running...\n", __FUNCTION__);
    int errors = 0;

    // 1. The drain gives up at its deadline while a lease is still held.
    {
        bool leased = sqlite_lease_acquire_cleanup();
        usec_t started = now_monotonic_usec();
        netdata_mutex_lock(&sqlite_lifetime_mutex);
        bool drained_held = sqlite_leases_drain_locked(50 * USEC_PER_MS);
        netdata_mutex_unlock(&sqlite_lifetime_mutex);
        usec_t waited_ut = now_monotonic_usec() - started;
        if (leased)
            sqlite_lease_release();

        netdata_mutex_lock(&sqlite_lifetime_mutex);
        bool drained_free = sqlite_leases_drain_locked(50 * USEC_PER_MS);
        netdata_mutex_unlock(&sqlite_lifetime_mutex);

        bool ok = leased && !drained_held && waited_ut >= 50 * USEC_PER_MS && drained_free;
        fprintf(stderr, "SQLITE TEARDOWN TEST: drain deadline with a lease held: %s after %llu ms, "
                        "then %s with none: %s\n",
                drained_held ? "drained" : "timed out", (unsigned long long)(waited_ut / USEC_PER_MS),
                drained_free ? "drained" : "timed out", ok ? "OK" : "FAILED");
        errors += !ok;
    }

    // 2. sqlite_close_databases() refuses new leases and waits for the admitted one, then tears down.
    {
        struct sqlite_teardown_test t = { 0 };
        ND_THREAD *holder = sqlite_teardown_test_start("SQLTEST_GATE", sqlite_teardown_test_database_holder, &t);
        sqlite_close_databases();
        usec_t returned_ut = now_monotonic_usec();
        __atomic_store_n(&t.done, true, __ATOMIC_RELEASE);
        if (holder)
            nd_thread_join(holder);

        bool waited = holder && returned_ut >= __atomic_load_n(&t.released_ut, __ATOMIC_ACQUIRE);
        bool ok = holder && t.refused && waited && !sqlite_teardown_is_unsafe() && sqlite_lease_test_leases() == 0;
        fprintf(stderr, "SQLITE TEARDOWN TEST: closing the databases while a lease is held: %s%s%s%s%s\n",
                ok ? "OK" : "FAILED",
                holder ? "" : " - no lease taken",
                holder && !t.refused ? " - new leases admitted after the gate" : "",
                holder && !waited ? " - did not wait for the lease" : "",
                sqlite_teardown_is_unsafe() ? " - teardown suppressed" : "");
        errors += !ok;
    }

    fprintf(stderr, "SQLITE TEARDOWN TEST: %s\n", errors ? "FAILED" : "OK");
    return errors ? 1 : 0;
}
