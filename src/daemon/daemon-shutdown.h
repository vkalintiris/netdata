// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_DAEMON_SHUTDOWN_H
#define NETDATA_DAEMON_SHUTDOWN_H

#include "libnetdata/libnetdata.h"

void cancel_main_threads(void);

void abort_on_fatal_disable(void);
void abort_on_fatal_enable(void);

#if !defined(OS_WINDOWS)
#define ND_EXIT_NORETURN NORETURN
#else
#define ND_EXIT_NORETURN
#endif

void netdata_exit_gracefully(EXIT_REASON reason, bool exit_when_done);
void netdata_exit_fatal(void);
NORETURN void netdata_exit_process(int status);

// Shutdown stops waiting for work that may still run. The status file says it, and the process ends without destructors.
void netdata_exit_abandons(const char *who, const char *what);
// The same for a thread that still uses a database, or may do so: the file stays open, and the next start finds all that is stored.
void netdata_exit_leaves_database_open(const char *reason);

#endif //NETDATA_DAEMON_SHUTDOWN_H
