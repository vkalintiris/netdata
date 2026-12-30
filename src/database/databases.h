// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_DATABASES_H
#define NETDATA_DATABASES_H

// The databases are in Rust: src/crates/netdata-database.

// Comes before a database is opened. Returns 0, or 1 when SQLite cannot be used.
int databases_start(void);

// Nothing is stored or loaded from now on. A file that some thread still uses after some seconds stays open.
void databases_close(void);

#endif //NETDATA_DATABASES_H
