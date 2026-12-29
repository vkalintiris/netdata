// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_SQLITE_CHECKPOINTS_H
#define NETDATA_SQLITE_CHECKPOINTS_H

// SQLite writes to a log first (netdata-meta.db-wal), and a checkpoint copies the log into the file. By default whoever commits the
// 1000th page does that, and all others wait for it, for example an alert. Between these two a thread of its own does it.
//
// Does nothing when the database has no such log.
void metadata_checkpoints_start(void);
void metadata_checkpoints_stop(void);

// Has the thread copy what is in the log now.
void metadata_checkpoint_ask(void);

// For who writes a lot, before a transaction: when the log is large, waits until the thread has copied it. The caller must not hold a
// lock that others need to write.
void metadata_checkpoint_wait(void);

#endif //NETDATA_SQLITE_CHECKPOINTS_H
