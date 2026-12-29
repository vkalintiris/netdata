// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_PULSE_SQLITE3_H
#define NETDATA_PULSE_SQLITE3_H

#include "daemon/common.h"

void pulse_sqlite3_query_completed(bool success, bool busy, bool locked);
void pulse_sqlite3_row_completed(void);

// the statements of the crate `netdata-database`, which counts them itself
void pulse_sqlite3_add(uint64_t ok, uint64_t failed, uint64_t busy, uint64_t locked, uint64_t rows);

#if defined(PULSE_INTERNALS)
void pulse_sqlite3_do(bool extended);
#endif

#endif //NETDATA_PULSE_SQLITE3_H
