// SPDX-License-Identifier: GPL-3.0-or-later

#include "sqlite_checkpoints.h"
#include "sqlite_metadata.h"

// as SQLite's own default
#define CHECKPOINT_PAGES (1000)

// The log begins anew only when all of it is copied and a write comes after that. While somebody writes without a pause the thread is
// never done, so from this size on the writers copy too.
#define CHECKPOINT_BY_WRITERS_BYTES (64 * 1024 * 1024)

static struct {
    netdata_mutex_t mutex;
    netdata_cond_t cond;
    bool is_asked;
    bool ends;

    ND_THREAD *thread;
    sqlite3 *database;          // of the thread
    int most_pages;             // CHECKPOINT_BY_WRITERS_BYTES
    int copied_by_writers;      // the size of the log, in pages, at their last checkpoint; guarded by db_meta's mutex
} checkpoints;

static void __attribute__((constructor)) checkpoints_init(void) {
    netdata_mutex_init(&checkpoints.mutex);
    netdata_cond_init(&checkpoints.cond);
}

static void checkpoints_main(void *arg __maybe_unused) {
    netdata_mutex_lock(&checkpoints.mutex);
    while(!checkpoints.ends) {
        if(!checkpoints.is_asked) {
            netdata_cond_wait(&checkpoints.cond, &checkpoints.mutex);
            continue;
        }
        checkpoints.is_asked = false;
        netdata_mutex_unlock(&checkpoints.mutex);

        int rc = sqlite3_wal_checkpoint_v2(checkpoints.database, NULL, SQLITE_CHECKPOINT_PASSIVE, NULL, NULL);
        // busy: a writer copies now
        if(rc != SQLITE_OK && rc != SQLITE_BUSY && rc != SQLITE_INTERRUPT) {
            nd_log_limit_static_global_var(erl, 60, 0);
            nd_log_limit(&erl, NDLS_DAEMON, NDLP_ERR, "METADATA: a checkpoint failed: %s", sqlite3_errstr(rc));
        }

        netdata_mutex_lock(&checkpoints.mutex);
    }
    netdata_mutex_unlock(&checkpoints.mutex);
}

void metadata_checkpoint_ask(void) {
    netdata_mutex_lock(&checkpoints.mutex);
    checkpoints.is_asked = true;
    netdata_cond_signal(&checkpoints.cond);
    netdata_mutex_unlock(&checkpoints.mutex);
}

// SQLite calls it after each commit, with the mutex of the connection.
static int after_commit(void *data __maybe_unused, sqlite3 *database, const char *name, int pages) {
    if(pages < checkpoints.most_pages) {
        checkpoints.copied_by_writers = 0;
        if(pages >= CHECKPOINT_PAGES)
            metadata_checkpoint_ask();
    }
    // the thread is not asked any more: it would keep the writers from it
    else if(pages - checkpoints.copied_by_writers >= CHECKPOINT_PAGES &&
            sqlite3_wal_checkpoint_v2(database, name, SQLITE_CHECKPOINT_PASSIVE, NULL, NULL) == SQLITE_OK)
        checkpoints.copied_by_writers = pages;

    // a failure here would become one of the statement, which is stored
    return SQLITE_OK;
}

void metadata_checkpoints_start(void) {
    if(!sql_metadata_has_readers())
        return;

    // the user may have chosen that nothing waits for the disk
    int synchronous = sqlite_get_pragma_value(db_meta, "PRAGMA synchronous");
    char sql[64];
    snprintfz(sql, sizeof(sql) - 1, "PRAGMA synchronous=%d", synchronous);

    int rc = sqlite3_open_v2(sqlite3_db_filename(db_meta, "main"), &checkpoints.database, SQLITE_OPEN_READWRITE | SQLITE_OPEN_NOMUTEX, NULL);
    if(rc == SQLITE_OK)
        rc = sqlite3_exec(checkpoints.database, sql, NULL, NULL, NULL);
    // it learns only from the file that there is a log
    if(rc == SQLITE_OK)
        rc = sqlite3_exec(checkpoints.database, "SELECT COUNT(*) FROM sqlite_master", NULL, NULL, NULL);

    if(rc == SQLITE_OK) {
        checkpoints.is_asked = checkpoints.ends = false;
        checkpoints.most_pages = CHECKPOINT_BY_WRITERS_BYTES / sqlite_get_pragma_value(db_meta, "PRAGMA page_size");
        checkpoints.thread = nd_thread_create("CHECKPOINT", NETDATA_THREAD_OPTION_DEFAULT, checkpoints_main, NULL);
    }
    if(!checkpoints.thread) {
        nd_log_daemon(NDLP_WARNING, "METADATA: those who write also do the checkpoints: %s", sqlite3_errstr(rc));
        sqlite3_close_v2(checkpoints.database);
        checkpoints.database = NULL;
        return;
    }
    sqlite3_wal_hook(db_meta, after_commit, NULL);
}

void metadata_checkpoints_stop(void) {
    if(!checkpoints.thread)
        return;

    sqlite3_wal_autocheckpoint(db_meta, CHECKPOINT_PAGES);

    netdata_mutex_lock(&checkpoints.mutex);
    checkpoints.ends = true;
    netdata_cond_signal(&checkpoints.cond);
    netdata_mutex_unlock(&checkpoints.mutex);
    sqlite3_interrupt(checkpoints.database);

    nd_thread_join(checkpoints.thread);
    checkpoints.thread = NULL;
    sqlite3_close_v2(checkpoints.database);
    checkpoints.database = NULL;
}
