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
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// So long who has it of [`Database::lock_last`] can keep the connection when others want it. An event of health waits no
/// longer than this and a commit. Shorter turns would write the same pages again and again, which a slow disk has no time for.
const TURN: Duration = Duration::from_millis(250);
/// So long those of [`Database::lock`] go first, when they come one after the other.
const COURTESY: Duration = Duration::from_millis(100);
/// Who comes back within this time is not done yet.
const PAUSE: Duration = Duration::from_millis(5);
/// The pages in the log from which on a commit copies them itself, although a connection of its own should do it: 128 MiB.
/// It is there for a disk on which that one never gets done.
const LOG_TOO_LONG: u32 = 32_768;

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
    /// The threads that wait in [`Database::lock`].
    waiting: AtomicUsize,
    opened: Instant,
    /// When one of them gave the connection back, in milliseconds after `opened`.
    last_use: AtomicU64,
    /// Only for checkpoints, see [`Database::checkpoint_apart`].
    checkpoints: Mutex<Option<Conn>>,
    /// Emptied before the connection is closed.
    handle: Mutex<Option<Handle>>,
    closed: AtomicBool,
    counters: Arc<Counters>,
    marker: Option<Arc<Marker>>,
}

/// The writing connection, held by one thread.
pub struct Guard<'a> {
    conn: MutexGuard<'a, Option<Conn>>,
    /// Of [`Database::lock`]: to note when it ends.
    of: Option<&'a Database>,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if let Some(database) = self.of {
            database.last_use.store(database.age(), Ordering::Relaxed);
        }
    }
}

impl Deref for Guard<'_> {
    type Target = Conn;

    fn deref(&self) -> &Conn {
        self.conn.as_ref().expect("checked when the guard was made")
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
            waiting: AtomicUsize::new(0),
            opened: Instant::now(),
            last_use: AtomicU64::new(0),
            checkpoints: Mutex::new(None),
            closed: AtomicBool::new(false),
            counters,
            marker,
        }
    }

    /// Waits for the writing connection.
    pub fn lock(&self) -> Result<Guard<'_>, Unavailable> {
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let guard = self.lock_now();
        self.waiting.fetch_sub(1, Ordering::Relaxed);
        guard.map(|mut guard| {
            guard.of = Some(self);
            guard
        })
    }

    /// [`Self::lock`] for work that is long and not urgent: those who want the connection there have it first, for a moment.
    /// The mutex does not see to it. Such work has to ask [`Self::is_turn_over`] often, and then give the connection back.
    pub fn lock_last(&self) -> Result<Guard<'_>, Unavailable> {
        let begun = Instant::now();
        while self.is_in_use() && begun.elapsed() < COURTESY {
            thread::sleep(Duration::from_millis(1));
        }
        self.lock_now()
    }

    /// Whether who has the connection of [`Self::lock_last`] since `begun` should give it back.
    pub fn is_turn_over(&self, begun: Instant) -> bool {
        self.is_wanted() && begun.elapsed() >= TURN
    }

    /// Whether a thread waits in [`Self::lock`].
    pub fn is_wanted(&self) -> bool {
        self.waiting.load(Ordering::Relaxed) > 0
    }

    fn is_in_use(&self) -> bool {
        let last_use = self.last_use.load(Ordering::Relaxed);
        let pause = Duration::from_millis(self.age().saturating_sub(last_use));
        self.is_wanted() || last_use > 0 && pause < PAUSE
    }

    fn age(&self) -> u64 {
        u64::try_from(self.opened.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn lock_now(&self) -> Result<Guard<'_>, Unavailable> {
        self.check()?;
        // a panicking holder has its transaction rolled back, so the connection stays good
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        // it may have started to close while this thread waited
        self.check()?;
        if writer.is_none() {
            return Err(Unavailable::Closed);
        }
        Ok(Guard {
            conn: writer,
            of: None,
        })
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

    /// From now on [`Self::checkpoint`] has a connection of its own, and commits do not copy the log into the database any
    /// more. That is the only time SQLite waits for the disk, and a small commit would wait for the pages of all others.
    /// Who calls this has to call that one regularly. A database in memory has no log.
    pub fn checkpoint_apart(&self) -> rusqlite::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(path, flags)?;
        let conn = Conn::new(db, Arc::clone(&self.counters), self.marker.clone())?;
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(writer) = writer.as_ref() else {
            return Ok(());
        };
        // the user may have chosen that nothing waits for the disk
        let synchronous: i64 = writer
            .raw()
            .pragma_query_value(None, "synchronous", |row| row.get(0))?;
        conn.raw().pragma_update(None, "synchronous", synchronous)?;
        // it learns only from the file that there is a log
        conn.exec("SELECT count(*) FROM sqlite_master")?;
        writer
            .raw()
            .pragma_update(None, "wal_autocheckpoint", LOG_TOO_LONG)?;
        *self.checkpoints.lock().unwrap_or_else(|e| e.into_inner()) = Some(conn);
        Ok(())
    }

    /// Copies the log into the database, as far as readers allow. It waits for the disk; others can write meanwhile when
    /// [`Self::checkpoint_apart`] was called.
    pub fn checkpoint(&self) -> rusqlite::Result<()> {
        const SQL: &str = "PRAGMA wal_checkpoint(PASSIVE)";
        let apart = self.checkpoints.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conn) = apart.as_ref() {
            return conn.exec(SQL);
        }
        // the others take the writer first
        drop(apart);
        match self.lock_last() {
            Ok(writer) => writer.exec(SQL),
            Err(_) => Ok(()),
        }
    }

    /// No commit copies the log into the database any more: for the last writes of a stop, which must end in time. The
    /// close copies it, or the next start replays it. A closed database is left as it is.
    pub fn stop_checkpoints(&self) -> rusqlite::Result<()> {
        match self.lock() {
            Ok(writer) => writer.raw().pragma_update(None, "wal_autocheckpoint", 0),
            Err(_) => Ok(()),
        }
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
        // the last connection that closes copies the log and removes it; one that is stuck in the disk is left alone
        if let Ok(mut apart) = self.checkpoints.try_lock() {
            *apart = None;
        }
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
