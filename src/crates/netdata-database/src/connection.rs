// SPDX-License-Identifier: GPL-3.0-or-later
//! Opens the files, the only place that does.
use crate::{failure::Failure, settings, told, work::Work};
use rusqlite::{Connection, Error, OpenFlags, Transaction, TransactionBehavior, config::DbConfig};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// How long a statement waits for another program that has the file.
const WAIT: Duration = Duration::from_secs(1);

/// A full disk would fill the log.
const LOG_EVERY_US: u64 = 60_000_000;

/// More than any file of the Agent has.
const STATEMENTS: usize = 64;

/// A file of SQLite.
pub(crate) struct File {
    path: PathBuf,
    /// When the log got a line about it: monotonic, 0 for never.
    told_us: AtomicU64,
}

impl File {
    pub(crate) fn new(path: PathBuf) -> Self {
        let told_us = AtomicU64::new(0);
        Self { path, told_us }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Opens it to write, and makes it when there is none.
    /// `synchronous`: in place of the setting of the user. `version`: which one the file gets.
    pub(crate) fn write(
        &self,
        version: u32,
        synchronous: Option<&str>,
    ) -> Result<Writer<'_>, Failure> {
        let settings = settings::get();
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
        let connection = self.open(flags)?;
        let work = Work::new(self, &connection);
        let set = |name: &str, value: &str| work.run_once(&format!("PRAGMA {name}={value}"));
        // before the first table, or it has no effect
        set("auto_vacuum", &settings.auto_vacuum)?;
        set("synchronous", synchronous.unwrap_or(&settings.synchronous))?;
        set("journal_mode", &settings.journal_mode)?;
        set("temp_store", &settings.temp_store)?;
        set(
            "journal_size_limit",
            &settings.journal_size_limit.to_string(),
        )?;
        set("cache_size", &settings.cache_size.to_string())?;
        set("user_version", &version.to_string())?;
        set("optimize", "0x10002")?;
        drop(work);
        let file = self;
        Ok(Writer { file, connection })
    }

    /// Opens it only to read, while another connection may write.
    pub(crate) fn read(&self) -> Result<Reader<'_>, Failure> {
        let connection = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let file = self;
        Ok(Reader { file, connection })
    }

    fn open(&self, flags: OpenFlags) -> Result<Connection, Failure> {
        // `Connection` is for one thread at a time, so SQLite needs no lock of its own
        let flags = flags | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let open = || {
            let connection = Connection::open_with_flags(&self.path, flags)?;
            connection.busy_timeout(WAIT)?;
            // Without it, SQLite compiles some of the kept statements again when they get other values.
            connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)?;
            connection.set_prepared_statement_cache_capacity(STATEMENTS);
            Ok(connection)
        };
        open().map_err(|error| self.failed("opening it", &error))
    }

    /// Writes a line to the log, at most one a minute.
    pub(crate) fn failed(&self, what: &str, error: &Error) -> Failure {
        let now_us = told::monotonic_us().max(1);
        let told_us = self.told_us.load(Ordering::Relaxed);
        if told_us == 0 || now_us.saturating_sub(told_us) >= LOG_EVERY_US {
            self.told_us.store(now_us, Ordering::Relaxed);
            let name = self.path.file_name().unwrap_or_default().display();
            let code = error.sqlite_extended_error_code().unwrap_or_default();
            told::error(&format!("SQL: {name}: {error}: error {code}, in: {what}"));
        }
        Failure::from(error)
    }
}

/// The connection that writes to a file.
pub(crate) struct Writer<'a> {
    file: &'a File,
    connection: Connection,
}

impl Writer<'_> {
    /// All that `work` writes is one transaction, and is in the file when this returns `Ok`. Otherwise nothing is.
    pub(crate) fn write<T>(
        &mut self,
        work: impl FnOnce(&Work<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        // One work for BEGIN and COMMIT too, which `Transaction` runs itself.
        let within = self.work();
        // `&mut self` keeps a second one out, as the function without a check says.
        let begun = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate);
        let transaction = within.ended("BEGIN IMMEDIATE", begun)?;
        let done = work(&within)?;
        within.ended("COMMIT", transaction.commit())?;
        Ok(done)
    }

    /// Without a transaction around it: each statement is one.
    pub(crate) fn work(&self) -> Work<'_> {
        Work::new(self.file, &self.connection)
    }
}

/// A connection that only reads.
pub(crate) struct Reader<'a> {
    file: &'a File,
    connection: Connection,
}

impl Reader<'_> {
    pub(crate) fn work(&self) -> Work<'_> {
        Work::new(self.file, &self.connection)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
impl Writer<'_> {
    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }
}
