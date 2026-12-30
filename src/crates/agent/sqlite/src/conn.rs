// SPDX-License-Identifier: GPL-3.0-or-later
//! The one way to run statements: it retries, counts and notices damage as the C daemon does.

use crate::{
    failure::{InitFailure, Recovery, codes, statement_id},
    marker::Marker,
    stats::{CacheStat, Counters, db_status},
};
use rusqlite::{
    Batch, Connection, ErrorCode, Params, Row, fallible_iterator::FallibleIterator, ffi,
};
use std::{ops::ControlFlow, sync::Arc, thread, time::Duration};

/// `SQL_MAX_RETRY`
const MAX_TRIES: u32 = 100;
/// `SQLITE_INSERT_DELAY`
const RETRY_DELAY: Duration = Duration::from_millis(10);
/// More than the distinct statements of the daemon.
const CACHED_STATEMENTS: usize = 128;

/// One SQLite connection.
///
/// The `sql` of [`execute`](Self::execute) and the queries is prepared once per connection and kept. For statements
/// built at run time use `execute_uncached`.
pub struct Conn {
    db: Connection,
    counters: Arc<Counters>,
    marker: Option<Arc<Marker>>,
}

fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

impl Conn {
    pub(crate) fn new(
        db: Connection,
        counters: Arc<Counters>,
        marker: Option<Arc<Marker>>,
    ) -> rusqlite::Result<Self> {
        // rusqlite waits 5 s by default, C not at all unless it says so
        db.busy_timeout(Duration::ZERO)?;
        db.set_prepared_statement_cache_capacity(CACHED_STATEMENTS);
        Ok(Self {
            db,
            counters,
            marker,
        })
    }

    /// The `rusqlite` connection, for what this type does not offer (`changes()`, `last_insert_rowid()`, ...).
    /// Statements run directly on it are not retried, not counted, and their corruption errors go unnoticed.
    pub fn raw(&self) -> &Connection {
        &self.db
    }

    /// Runs one statement to its end. For an `INSERT`, `UPDATE` or `DELETE` returns the number of rows it changed.
    pub fn execute(&self, sql: &str, params: impl Params) -> rusqlite::Result<usize> {
        self.query(sql, params, |_| ControlFlow::Continue(()))?;
        Ok(self.db.changes() as usize)
    }

    /// [`execute`](Self::execute) for a statement that is made for this one time.
    pub(crate) fn execute_uncached(
        &self,
        sql: &str,
        params: impl Params,
    ) -> rusqlite::Result<usize> {
        let mut statement = self.db.prepare(sql)?;
        self.step(&mut statement, params, |_| ControlFlow::Continue(()))?;
        Ok(self.db.changes() as usize)
    }

    /// Gives each row to `row`, until it breaks.
    ///
    /// A busy or locked database is retried, as long as no row was delivered yet. A statement that writes must be
    /// read to its end.
    pub fn query(
        &self,
        sql: &str,
        params: impl Params,
        row: impl FnMut(&Row<'_>) -> ControlFlow<()>,
    ) -> rusqlite::Result<()> {
        let mut statement = self.db.prepare_cached(sql)?;
        self.step(&mut statement, params, row)
    }

    /// The first row, if any, mapped by `map`.
    pub fn query_first<T>(
        &self,
        sql: &str,
        params: impl Params,
        map: impl FnOnce(&Row<'_>) -> T,
    ) -> rusqlite::Result<Option<T>> {
        let mut map = Some(map);
        let mut first = None;
        self.query(sql, params, |row| {
            first = map.take().map(|map| map(row));
            ControlFlow::Break(())
        })?;
        Ok(first)
    }

    fn step(
        &self,
        statement: &mut rusqlite::Statement<'_>,
        params: impl Params,
        mut row: impl FnMut(&Row<'_>) -> ControlFlow<()>,
    ) -> rusqlite::Result<()> {
        let mut rows = statement.query(params)?;
        let mut delivered = false;
        let mut tries = 1;
        loop {
            let error = match rows.next() {
                Ok(Some(found)) => {
                    delivered = true;
                    self.counters.row();
                    if row(found).is_break() {
                        return Ok(());
                    }
                    continue;
                }
                Ok(None) => break,
                Err(error) => error,
            };
            if is_busy(&error) && !delivered && tries < MAX_TRIES {
                tries += 1;
                thread::sleep(RETRY_DELAY);
                // the failed step reset the statement and kept what is bound
                drop(rows);
                rows = statement.raw_query();
                continue;
            }
            if let Some(marker) = &self.marker {
                marker.step_failed(codes(&error).0);
            }
            let result = Err(error);
            self.counters.query(&result);
            return result;
        }
        self.counters.query(&Ok(()));
        Ok(())
    }

    /// `sqlite3_exec()`: every statement of `sql` to its end, without retries.
    pub(crate) fn exec(&self, sql: &str) -> rusqlite::Result<()> {
        let run = || {
            let mut batch = Batch::new(&self.db, sql);
            while let Some(mut statement) = batch.next()? {
                let mut rows = statement.raw_query();
                while rows.next()?.is_some() {}
            }
            Ok(())
        };
        let result = run();
        self.counters.query(&result);
        result
    }

    /// Runs statements separated by `;`, retrying all of them while the database is busy (`db_execute()`).
    pub fn execute_batch(&self, sql: &str) -> rusqlite::Result<()> {
        let mut tries = 1;
        loop {
            let Err(error) = self.exec(sql) else {
                return Ok(());
            };
            tracing::warn!("Failed to execute '{sql}': {error} -- attempt {tries}");
            if is_busy(&error) && tries < MAX_TRIES {
                tries += 1;
                thread::sleep(RETRY_DELAY);
                continue;
            }
            if let Some(marker) = &self.marker {
                marker.execute_failed(codes(&error).0);
            }
            return Err(error);
        }
    }

    /// Runs `work` in one transaction: committed when it returns `Ok`, rolled back when it returns `Err` or panics.
    pub fn transaction<T, E: From<rusqlite::Error>>(
        &self,
        work: impl FnOnce(&Self) -> Result<T, E>,
    ) -> Result<T, E> {
        struct Rollback<'a>(&'a Conn);
        impl Drop for Rollback<'_> {
            fn drop(&mut self) {
                if !self.0.db.is_autocommit() {
                    let _ = self.0.execute_batch("ROLLBACK");
                }
            }
        }

        self.execute_batch("BEGIN")?;
        let _rollback = Rollback(self);
        let done = work(self)?;
        self.execute_batch("COMMIT")?;
        Ok(done)
    }

    /// Runs the statements of an initialization one by one and stops at the first that fails
    /// (`init_database_batch()`).
    pub(crate) fn init_batch<S: AsRef<str>>(
        &self,
        batch: &[S],
        stage: &'static str,
    ) -> Result<(), InitFailure> {
        for (index, sql) in batch.iter().enumerate() {
            let sql = sql.as_ref();
            let Err(error) = self.exec(sql) else { continue };
            tracing::error!("SQLite error during database initialization: {error}");
            tracing::error!("SQLite failed statement {sql}");
            return Err(self.init_failure(&error, stage, statement_id(sql, index)));
        }
        Ok(())
    }

    /// Describes a failure and asks for recovery when it is corruption.
    pub(crate) fn init_failure(
        &self,
        error: &rusqlite::Error,
        stage: &'static str,
        statement: String,
    ) -> InitFailure {
        let (code, extended_code) = codes(error);
        let os_errno = if code == ffi::SQLITE_CANTOPEN || code == ffi::SQLITE_IOERR {
            // SAFETY: the handle belongs to `self.db`, which is open and used only by this thread.
            unsafe { ffi::sqlite3_system_errno(self.db.handle()) }
        } else {
            0
        };
        let mut recovery = Recovery::None;
        if code == ffi::SQLITE_CORRUPT || code == ffi::SQLITE_NOTADB {
            match self
                .marker
                .as_ref()
                .and_then(|marker| marker.init_failed(code))
            {
                Some(true) => {
                    tracing::error!("Database is corrupted will attempt to fix");
                    recovery = Recovery::Requested;
                }
                Some(false) => recovery = Recovery::NotMarked,
                None => {}
            }
        }
        InitFailure {
            stage,
            statement,
            code,
            extended_code,
            os_errno,
            recovery,
        }
    }

    /// The integer that a statement answers with, 0 when it fails. For `sqlite3_exec()` callbacks of C.
    pub(crate) fn exec_integer(&self, sql: &str, params: impl Params) -> i64 {
        let mut value = 0;
        let run = || {
            let mut statement = self.db.prepare(sql)?;
            let mut rows = statement.query(params)?;
            while let Some(row) = rows.next()? {
                value = crate::column::int64(row, 0);
            }
            Ok(())
        };
        let result = run();
        self.counters.query(&result);
        if let Err(error) = result {
            tracing::info!("Error checking the database with '{sql}': {error}");
            return 0;
        }
        value
    }

    fn pragma(&self, sql: &str) -> Option<i64> {
        self.query_first(sql, [], |row| crate::column::int64(row, 0))
            .ok()
            .flatten()
    }

    /// `PRAGMA freelist_count`
    pub fn free_page_count(&self) -> Option<i64> {
        self.pragma("PRAGMA freelist_count")
    }

    /// `PRAGMA page_count`
    pub fn page_count(&self) -> Option<i64> {
        self.pragma("PRAGMA page_count")
    }

    /// The size of the database in bytes: page size times page count, 0 if unknown.
    pub fn size(&self) -> u64 {
        let size = self
            .pragma("PRAGMA page_size")
            .zip(self.page_count())
            .map_or(0, |(size, count)| size.saturating_mul(count));
        u64::try_from(size).unwrap_or(0)
    }

    /// A page cache counter of this connection.
    pub fn cache_stat(&self, stat: CacheStat) -> Option<i32> {
        // SAFETY: the handle belongs to `self.db`, which is open; only the thread that holds a `Conn` uses it,
        // but for the statistics of the writer, which is opened with a mutex.
        unsafe { db_status(self.db.handle(), stat) }
    }
}
