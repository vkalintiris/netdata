// SPDX-License-Identifier: GPL-3.0-or-later
//! A database that stays open while the daemon runs, for any number of threads.

use crate::{
    conn::Conn,
    marker::Marker,
    stats::{CacheStat, Counters, db_status},
};
use rusqlite::{Connection, OpenFlags, ffi};
use std::{
    fmt,
    ops::Deref,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Why a database cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// It was closed.
    Closed,
    /// `ml.db` reported corruption in this run.
    Damaged,
    /// A database in memory has no second connection.
    InMemory,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "the database is closed",
            Self::Damaged => "the database is damaged",
            Self::InMemory => "the database is in memory",
        })
    }
}

impl std::error::Error for Unavailable {}

/// Why [`Database::open_reader`] gave no connection.
#[derive(Debug)]
pub enum ReaderError {
    Unavailable(Unavailable),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for ReaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(why) => why.fmt(f),
            Self::Sqlite(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ReaderError {}

impl From<Unavailable> for ReaderError {
    fn from(why: Unavailable) -> Self {
        Self::Unavailable(why)
    }
}

impl From<rusqlite::Error> for ReaderError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// The handle of the writing connection, for what does not wait for the writer.
struct Handle(*mut ffi::sqlite3);

// SAFETY: the connection is opened with `SQLITE_OPEN_FULL_MUTEX`, so SQLite itself serializes the calls on it.
unsafe impl Send for Handle {}

/// An open database. See the crate documentation for the writer model.
pub struct Database {
    name: &'static str,
    /// None for a database in memory.
    path: Option<PathBuf>,
    writer: Mutex<Option<Conn>>,
    /// Emptied before the connection is closed.
    handle: Mutex<Option<Handle>>,
    closed: AtomicBool,
    counters: Arc<Counters>,
    marker: Option<Arc<Marker>>,
}

/// The writing connection, held by one thread.
pub struct Guard<'a>(MutexGuard<'a, Option<Conn>>);

impl Deref for Guard<'_> {
    type Target = Conn;

    fn deref(&self) -> &Conn {
        self.0.as_ref().expect("checked when the guard was made")
    }
}

impl Database {
    pub(crate) fn new(
        name: &'static str,
        path: Option<PathBuf>,
        conn: Conn,
        counters: Arc<Counters>,
        marker: Option<Arc<Marker>>,
    ) -> Self {
        // SAFETY: only the pointer is taken; it is used while `conn` is open.
        let handle = Handle(unsafe { conn.raw().handle() });
        Self {
            name,
            path,
            handle: Mutex::new(Some(handle)),
            writer: Mutex::new(Some(conn)),
            closed: AtomicBool::new(false),
            counters,
            marker,
        }
    }

    /// Waits for the writing connection.
    pub fn lock(&self) -> Result<Guard<'_>, Unavailable> {
        self.check()?;
        // a panicking holder has its transaction rolled back, so the connection stays good
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        // it may have started to close while this thread waited
        self.check()?;
        if writer.is_none() {
            return Err(Unavailable::Closed);
        }
        Ok(Guard(writer))
    }

    fn check(&self) -> Result<(), Unavailable> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Unavailable::Closed);
        }
        if self.marker.as_ref().is_some_and(|m| m.is_unusable()) {
            return Err(Unavailable::Damaged);
        }
        Ok(())
    }

    /// A new read-only connection of its own, which sees what is committed and does not take the writer lock.
    /// It has none of the SQL functions of the writer. Damage that it sees is marked as that of the writer is.
    pub fn open_reader(&self) -> Result<Conn, ReaderError> {
        self.check()?;
        let path = self.path.as_ref().ok_or(Unavailable::InMemory)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(path, flags)?;
        Ok(Conn::new(
            db,
            Arc::clone(&self.counters),
            self.marker.clone(),
        )?)
    }

    /// A page cache counter of the writing connection, without waiting for a transaction of the writer: at most
    /// for the statement that is running. None once closed. For the statistics of
    /// `sql_metadata_cache_stats()` and `sql_context_cache_stats()`.
    pub fn cache_stat(&self, stat: CacheStat) -> Option<i32> {
        let handle = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let handle = handle.as_ref()?;
        // SAFETY: the connection is open while the handle is there, and it has a mutex of its own.
        unsafe { db_status(handle.0, stat) }
    }

    /// Runs `PRAGMA optimize` and closes. From the call on, nothing new is admitted.
    ///
    /// When a thread does not give the connection back within `patience`, it is left open and `false` returned:
    /// the WAL is then replayed at the next start, which is safe, unlike closing under a running statement.
    pub fn close(&self, patience: Duration) -> bool {
        self.closed.store(true, Ordering::Release);
        let until = Instant::now() + patience;
        let mut writer = loop {
            match self.writer.try_lock() {
                Ok(writer) => break writer,
                Err(TryLockError::Poisoned(writer)) => break writer.into_inner(),
                Err(TryLockError::WouldBlock) if Instant::now() < until => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => {
                    tracing::warn!("{}: the database is still in use and stays open", self.name);
                    return false;
                }
            }
        };
        if let Some(conn) = writer.take() {
            // execute_batch() logs what fails
            let _ = conn.execute_batch("PRAGMA optimize");
            tracing::info!("{}: Closing sqlite database", self.name);
            *self.handle.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        true
    }

    /// Whether the WAL file is at most ten times `journal_size_limit` (`sql_metadata_wal_size_acceptable()`).
    pub fn wal_size_acceptable(&self, journal_size_limit: i64) -> bool {
        let Some(path) = &self.path else { return true };
        let mut wal = path.clone().into_os_string();
        wal.push("-wal");
        let size =
            std::fs::metadata(wal).map_or(-1, |m| i64::try_from(m.len()).unwrap_or(i64::MAX));
        size <= journal_size_limit.saturating_mul(10)
    }
}
