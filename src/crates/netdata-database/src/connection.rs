// SPDX-License-Identifier: GPL-3.0-or-later
//! Opens the files, the only place that does.
use crate::{failure::Failure, interface::Cache, loose, settings, told, work::Work};
use rusqlite::{
    Connection, Error, ErrorCode, InterruptHandle, OpenFlags, Transaction, TransactionBehavior,
    config::DbConfig, ffi, hooks::Wal, wal::CheckpointMode,
};
use std::{
    fmt::Display,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

const TO_WRITE: OpenFlags = OpenFlags::SQLITE_OPEN_READ_WRITE.union(OpenFlags::SQLITE_OPEN_CREATE);

/// How long a statement waits for another program that has the file.
const WAIT: Duration = Duration::from_secs(1);

/// A full disk would fill the log.
const LOG_EVERY_US: u64 = 60_000_000;

/// More than any file of the Agent has.
const STATEMENTS: usize = 64;

/// Above it, [`Writer::shrink`] does something.
const MOST_FREE_PERCENT: i64 = 5;

/// How many of the free pages go at once.
const SHRINK_PERCENT: i64 = 10;

/// A file of SQLite.
pub(crate) struct File {
    path: PathBuf,
    /// When the log got a line about it: monotonic, 0 for never.
    told_us: AtomicU64,
}

impl File {
    pub(crate) fn new(path: PathBuf) -> Arc<Self> {
        let told_us = AtomicU64::new(0);
        Arc::new(Self { path, told_us })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.display().to_string()
    }

    /// Opens it to write, and makes it when there is none.
    pub(crate) fn write(self: &Arc<Self>) -> Result<Writer, Failure> {
        self.try_write().map_err(|error| Failure::from(&error))
    }

    /// As [`File::write`], for who has to say more than that it failed.
    pub(crate) fn try_write(self: &Arc<Self>) -> Result<Writer, Error> {
        let connection = self.open(TO_WRITE)?;
        let file = Arc::clone(self);
        Ok(Writer { file, connection })
    }

    /// Opens it only to read, while another connection may write.
    pub(crate) fn read(self: &Arc<Self>) -> Result<Reader, Failure> {
        let connection = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY);
        let connection = connection.map_err(|error| Failure::from(&error))?;
        let file = Arc::clone(self);
        let reader = Reader { file, connection };
        let settings = settings::get();
        // or a large sort goes to a file
        for sql in [
            format!("PRAGMA temp_store={}", settings.temp_store),
            format!("PRAGMA cache_size={}", settings.cache_size),
        ] {
            reader.work().run_once(&sql)?;
        }
        Ok(reader)
    }

    /// For SQLite's own function that repairs it.
    #[cfg(feature = "recover")]
    pub(crate) fn open_to_repair(&self) -> Result<Connection, Error> {
        let connection = self.open(TO_WRITE)?;
        // Has SQLite look at the log, which it removes at the end only then. The answer, or that there is none, is not needed.
        let _ = connection.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()));
        Ok(connection)
    }

    /// Why the system did not open it, 0 if it was not the system. SQLite forgets that together with the connection.
    pub(crate) fn os_error_of_opening(&self, error: &Error) -> i32 {
        if error.sqlite_error_code() != Some(ErrorCode::CannotOpen) {
            return 0;
        }
        let opened = OpenOptions::new().read(true).write(true).open(&self.path);
        opened
            .err()
            .and_then(|error| error.raw_os_error())
            .unwrap_or_default()
    }

    fn open(&self, flags: OpenFlags) -> Result<Connection, Error> {
        if flags == TO_WRITE {
            self.share_rights();
        }
        // `Connection` is for one thread at a time, so SQLite needs no lock of its own
        let mut flags = flags | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        // only a test has one: all other paths are absolute
        if self.path.starts_with("file:") {
            flags |= OpenFlags::SQLITE_OPEN_URI;
        }
        let open = || {
            let connection = Connection::open_with_flags(&self.path, flags)?;
            connection.busy_timeout(WAIT)?;
            // Without it, SQLite compiles some of the kept statements again when they get other values.
            connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)?;
            connection.set_prepared_statement_cache_capacity(STATEMENTS);
            // The SQLite of a system may not take a text in double quotes, so no statement here may have one.
            #[cfg(test)]
            for quotes in [
                DbConfig::SQLITE_DBCONFIG_DQS_DML,
                DbConfig::SQLITE_DBCONFIG_DQS_DDL,
            ] {
                connection.set_db_config(quotes, false)?;
            }
            Ok(connection)
        };
        open().inspect_err(|error| {
            self.failed("opening it", error);
        })
    }

    /// SQLite makes the two files beside a database with the rights that it has then. Those of one that was read-only stay so, and
    /// then nobody can open it, also after it can be written again.
    fn share_rights(&self) {
        let Ok(rights) = fs::metadata(&self.path).map(|file| file.permissions()) else {
            return;
        };
        if rights.readonly() {
            return;
        }
        for end in ["-wal", "-shm"] {
            let mut path = self.path.clone().into_os_string();
            path.push(end);
            // not through a link, which could lead to a file of somebody else
            let is_read_only = fs::symlink_metadata(&path)
                .is_ok_and(|beside| beside.is_file() && beside.permissions().readonly());
            if is_read_only && let Err(error) = fs::set_permissions(&path, rights.clone()) {
                let path = Path::new(&path).display();
                told::error(&format!("SQL: {path} cannot be made writable: {error}"));
            }
        }
    }

    /// Writes a line to the log, at most one a minute. None for a statement that this process ended.
    pub(crate) fn failed(&self, what: &str, error: &Error) -> Failure {
        let failure = Failure::from(error);
        if failure == Failure::Closed {
            return failure;
        }
        let now_us = told::monotonic_us().max(1);
        let told_us = self.told_us.load(Ordering::Relaxed);
        if told_us == 0 || now_us.saturating_sub(told_us) >= LOG_EVERY_US {
            self.told_us.store(now_us, Ordering::Relaxed);
            let name = self.name();
            let code = error.sqlite_extended_error_code().unwrap_or_default();
            told::error(&format!("SQL: {name}: {error}: error {code}, in: {what}"));
        }
        failure
    }
}

/// The connection that writes to a file.
pub(crate) struct Writer {
    file: Arc<File>,
    connection: Connection,
}

impl Writer {
    /// Must come first, before there is a table.
    /// `synchronous`: in place of the setting of the user. `version`: which one the file gets.
    pub(crate) fn set_up(&self, version: u32, synchronous: Option<&str>) -> Result<(), Failure> {
        let work = self.work();
        let mut statements = Self::settings(version.into(), synchronous).into_iter();
        statements.try_for_each(|sql| work.run_once(&sql))
    }

    /// The statements of [`Writer::set_up`].
    pub(crate) fn settings(version: i64, synchronous: Option<&str>) -> [String; 8] {
        let settings = settings::get();
        let set = |name, value: &dyn Display| format!("PRAGMA {name}={value}");
        [
            // before the first table, or it has no effect
            set("auto_vacuum", &settings.auto_vacuum),
            set("synchronous", &synchronous.unwrap_or(&settings.synchronous)),
            set("journal_mode", &settings.journal_mode),
            set("temp_store", &settings.temp_store),
            set("journal_size_limit", &settings.journal_size_limit),
            set("cache_size", &settings.cache_size),
            set("user_version", &version),
            set("optimize", &"0x10002"),
        ]
    }

    /// Whether the log stays when the last connection closes, and the file as it is.
    pub(crate) fn keep_log_at_end(&self, keeps: bool) -> Result<(), Error> {
        let option = DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
        self.connection.set_db_config(option, keeps).map(|_| ())
    }

    /// What the system said when SQLite could not open, read or write last.
    pub(crate) fn os_error(&self) -> i32 {
        // SAFETY: the connection lives as long as `self`.
        unsafe { ffi::sqlite3_system_errno(self.connection.handle()) }
    }

    /// Has `has_to_copy` called after each commit to a file with a WAL, with the number of its pages. When it returns `true`, this
    /// connection copies them into the file.
    pub(crate) fn after_commit(
        &mut self,
        mut has_to_copy: impl FnMut(i32) -> bool + Send + 'static,
    ) -> Result<(), Failure> {
        let hook = move |wal: &mut Wal, pages| {
            if has_to_copy(pages) {
                // a failure here would become one of the commit, which is done
                let _ = wal.checkpoint_v2(CheckpointMode::PASSIVE);
            }
            Ok(())
        };
        let set = self.connection.wal_hook(Some(hook));
        set.map_err(|error| self.file.failed("a hook for its commits", &error))
    }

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

    /// Whether one has begun and is not over. SQLite can end one itself when a statement fails.
    pub(crate) fn is_in_transaction(&self) -> bool {
        !self.connection.is_autocommit()
    }

    /// Whether others can read while this writes. The file decides, not the setting.
    pub(crate) fn has_wal(&self) -> Result<bool, Failure> {
        let mut has_wal = false;
        self.work().each("PRAGMA journal_mode", [], |row| {
            has_wal = loose::text(row, 0).is_some_and(|mode| mode.eq_ignore_ascii_case("wal"));
            true
        })?;
        Ok(has_wal)
    }

    /// Gives a part of the free pages back to the disk, if there are many of them.
    pub(crate) fn shrink(&self) -> Result<(), Failure> {
        let work = self.work();
        let number = |sql| {
            let mut number = 0;
            work.each(sql, [], |row| {
                number = loose::integer(row, 0);
                true
            })?;
            Ok::<_, Failure>(number)
        };
        let (free, all) = (
            number("PRAGMA freelist_count")?,
            number("PRAGMA page_count")?,
        );
        if free > all * MOST_FREE_PERCENT / 100 {
            let pages = free * SHRINK_PERCENT / 100;
            work.run_once(&format!("PRAGMA incremental_vacuum({pages})"))?;
        }
        Ok(())
    }

    /// What the cache of the pages did since the connection is open.
    pub(crate) fn cache(&self) -> Cache {
        let figure = |which| {
            let (mut now, mut most) = (0, 0);
            // SAFETY: the connection lives as long as `self`, and SQLite writes to the two numbers only.
            unsafe {
                ffi::sqlite3_db_status(self.connection.handle(), which, &mut now, &mut most, 0)
            };
            u64::try_from(now).unwrap_or_default()
        };
        Cache {
            hits: figure(ffi::SQLITE_DBSTATUS_CACHE_HIT),
            misses: figure(ffi::SQLITE_DBSTATUS_CACHE_MISS),
            spills: figure(ffi::SQLITE_DBSTATUS_CACHE_SPILL),
            writes: figure(ffi::SQLITE_DBSTATUS_CACHE_WRITE),
        }
    }

    /// Ends the statement that runs, from another thread.
    pub(crate) fn interrupt(&self) -> InterruptHandle {
        self.connection.get_interrupt_handle()
    }

    /// Without a transaction around it: each statement is one.
    pub(crate) fn work(&self) -> Work<'_> {
        Work::new(&self.file, &self.connection)
    }
}

/// A connection that only reads.
pub(crate) struct Reader {
    file: Arc<File>,
    connection: Connection,
}

impl Reader {
    pub(crate) fn work(&self) -> Work<'_> {
        Work::new(&self.file, &self.connection)
    }
}

#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "agent-tests"))]
impl Writer {
    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }
}
