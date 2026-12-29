// SPDX-License-Identifier: GPL-3.0-or-later
//! What the C daemon counts for its `netdata.sqlite3_*` charts (`daemon/pulse/pulse-sqlite3.c`).

use rusqlite::{ErrorCode, ffi};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Counters shared by every connection of one [`Config`](crate::Config).
#[derive(Debug, Default)]
pub struct Counters {
    queries: AtomicU64,
    ok: AtomicU64,
    failed: AtomicU64,
    busy: AtomicU64,
    locked: AtomicU64,
    rows: AtomicU64,
}

/// The values of [`Counters`] at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CountersSnapshot {
    pub queries: u64,
    pub ok: u64,
    pub failed: u64,
    pub failed_busy: u64,
    pub failed_locked: u64,
    pub rows: u64,
}

impl Counters {
    pub fn snapshot(&self) -> CountersSnapshot {
        CountersSnapshot {
            queries: self.queries.load(Relaxed),
            ok: self.ok.load(Relaxed),
            failed: self.failed.load(Relaxed),
            failed_busy: self.busy.load(Relaxed),
            failed_locked: self.locked.load(Relaxed),
            rows: self.rows.load(Relaxed),
        }
    }

    pub(crate) fn row(&self) {
        self.rows.fetch_add(1, Relaxed);
    }

    /// One statement ended, after any retries.
    pub(crate) fn query<T>(&self, result: &rusqlite::Result<T>) {
        self.queries.fetch_add(1, Relaxed);
        let Err(error) = result else {
            self.ok.fetch_add(1, Relaxed);
            return;
        };
        self.failed.fetch_add(1, Relaxed);
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy) => self.busy.fetch_add(1, Relaxed),
            Some(ErrorCode::DatabaseLocked) => self.locked.fetch_add(1, Relaxed),
            _ => 0,
        };
    }
}

/// A page cache statistic of a connection, charted per database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheStat {
    Hit,
    Miss,
    Spill,
    Write,
}

impl CacheStat {
    fn op(self) -> i32 {
        match self {
            Self::Hit => ffi::SQLITE_DBSTATUS_CACHE_HIT,
            Self::Miss => ffi::SQLITE_DBSTATUS_CACHE_MISS,
            Self::Spill => ffi::SQLITE_DBSTATUS_CACHE_SPILL,
            Self::Write => ffi::SQLITE_DBSTATUS_CACHE_WRITE,
        }
    }
}

/// `sqlite3_db_status()` for a page cache statistic.
///
/// # Safety
///
/// `db` must be an open connection that no other thread uses, or one opened with `SQLITE_OPEN_FULL_MUTEX`.
pub(crate) unsafe fn db_status(db: *mut ffi::sqlite3, stat: CacheStat) -> Option<i32> {
    let (mut current, mut highest) = (0, 0);
    // SAFETY: the caller vouches for the handle; the two pointers are to local integers.
    let rc = unsafe { ffi::sqlite3_db_status(db, stat.op(), &mut current, &mut highest, 0) };
    (rc == ffi::SQLITE_OK).then_some(current)
}
