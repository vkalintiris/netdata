// SPDX-License-Identifier: GPL-3.0-or-later
//
// The recovery of the C daemon (recover_database() in sqlite_metadata.c).
//
// The recover extension needs the sqlite_dbpage table, which the SQLite that libsqlite3-sys builds for the rest of
// the daemon does not have. So this file holds a second, private copy of SQLite with that table: every symbol of it
// is static. Two copies must never have the same file open at once (POSIX locks are per process), which holds
// because recovery runs before the database is opened.

#define SQLITE_API static
#define SQLITE_EXTERN
#define SQLITE_CORE 1

#include "sqlite3.c"
#include "sqlite3recover.c"
#include "dbdata.c"

#define ND_BUSY_RETRIES 100
#define ND_BUSY_DELAY_MS 10
#define ND_HARD_HEAP_LIMIT (256 * 1024 * 1024)
#define ND_SOFT_HEAP_LIMIT (32 * 1024 * 1024)

// Returns 0 when the input cannot be opened or recovery cannot start. Otherwise 1, with the results of
// sqlite3_recover_run() and sqlite3_recover_finish().
int nd_sqlite_recover(const char *input, const char *output, int *run_rc, int *finish_rc)
{
    // the limits of sqlite_library_init() in sqlite_functions.c, for this copy
    sqlite3_hard_heap_limit64(ND_HARD_HEAP_LIMIT);
    sqlite3_soft_heap_limit64(ND_SOFT_HEAP_LIMIT);

    sqlite3 *database = 0;
    if (sqlite3_open(input, &database) != SQLITE_OK) {
        sqlite3_close_v2(database);
        return 0;
    }

    // This will remove the -shm and -wal files when we close the database
    for (int i = 0; i < ND_BUSY_RETRIES; i++) {
        int rc = sqlite3_exec(database, "select count(*) from sqlite_master limit 0", 0, 0, 0);
        if (rc != SQLITE_BUSY && rc != SQLITE_LOCKED)
            break;
        sqlite3_sleep(ND_BUSY_DELAY_MS);
    }

    int started = 0;
    sqlite3_recover *recover = sqlite3_recover_init(database, "main", output);
    if (recover) {
        *run_rc = sqlite3_recover_run(recover);
        *finish_rc = sqlite3_recover_finish(recover);
        started = 1;
    }

    sqlite3_close_v2(database);
    return started;
}
