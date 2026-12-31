// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_DATABASES_H
#define NETDATA_DATABASES_H

#include "libnetdata/libnetdata.h"

// The databases are in Rust: src/crates/netdata-database.

// Comes before a database is opened. Returns 0, or 1 when SQLite cannot be used.
int databases_start(void);

// Nothing is stored or loaded from now on. A file that some thread still uses after some seconds stays open.
void databases_close(void);

// When less time than this is left before the shutdown is aborted, nothing that takes long begins any more: no charts and models are
// stored, and no database is closed after that. A commit cannot be interrupted, and the steps after it need some of the time too.
#define DATABASES_CLOSE_SECONDS (30)

// So much of it stays for the steps after the databases. Closing one optimizes it and copies its log into the file.
#define DATABASES_RESERVE_SECONDS (10)

// Whether there is time to close them. abort_ut: when the shutdown is aborted, by the monotonic clock, or 0 for never.
bool databases_have_time_to_close(usec_t abort_ut);

// How long closing a database may take, for netdata_database_close_*().
uint64_t databases_ms_to_close(usec_t abort_ut);

// Remembers why a file could not be closed: a thread still uses it, or else the disk was too slow.
void databases_file_stays_open(const char *file, bool is_in_use);

// There is no time left: databases_close() and ml_fini() leave all of them open. The next start replays their logs.
void databases_leave_open(const char *reason);
bool databases_are_left_open(void);

#endif //NETDATA_DATABASES_H
