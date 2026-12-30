// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_SQLITE_FUNCTIONS_H
#define NETDATA_SQLITE_FUNCTIONS_H

// The databases are in Rust: src/crates/netdata-database.

// Comes before a database is opened. Returns 0, or 1 when SQLite cannot be used.
int sqlite_library_init(void);

// Nothing is stored or loaded from now on. A file that some thread still uses after some seconds stays open.
void sqlite_close_databases(void);

#endif //NETDATA_SQLITE_FUNCTIONS_H
