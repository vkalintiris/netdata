// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-database/src/alerts.rs at 5e09cda807, with what it used of connection.rs, work.rs, loose.rs and failure.rs.
// Changed: rusqlite and the `[sqlite]` settings of nd-sqlite, which opens only the files of C.
//! `alerts.db`: the alerts of `alerts.d` with their mails, rule files and log of transitions.
//!
//! The records are JSON. Here they are texts, and only what a question needs is a column. One thread writes, and any number
//! of threads read the log meanwhile.
use nd_sqlite::{
    Settings,
    rusqlite::{
        self, Connection, ErrorCode, OpenFlags, Params, Row, Transaction, TransactionBehavior,
        params, types::ValueRef,
    },
};
use std::{
    fs,
    io::ErrorKind,
    ops::RangeInclusive,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

/// How long a statement waits for another program that has the file.
const WAIT: Duration = Duration::from_secs(1);
/// A full disk would fill the log.
const LOG_EVERY: Duration = Duration::from_secs(60);
/// More than the statements of this file.
const STATEMENTS: usize = 64;

/// Why something with the database did not work. The log has the rest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    /// There is no such file.
    Missing,
    /// The content is broken, and no repetition helps.
    Damaged,
    /// It may work later, for example when the disk has space again.
    Failed,
}

/// NULL is 0, and a fraction is cut. None for a text. SQLite keeps in any column what it was given.
fn number(row: &Row<'_>, column: usize) -> Option<i64> {
    match row.get_ref(column) {
        Ok(ValueRef::Null) => Some(0),
        Ok(ValueRef::Integer(number)) => Some(number),
        Ok(ValueRef::Real(real)) => Some(real as i64),
        _ => None,
    }
}

fn text(row: &Row<'_>, column: usize) -> Option<String> {
    match row.get_ref(column) {
        Ok(ValueRef::Text(text)) => Some(String::from_utf8_lossy(text).into_owned()),
        _ => None,
    }
}

const VERSION: u32 = 1;

const TABLES: [&str; 7] = [
    "CREATE TABLE IF NOT EXISTS state (name TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID",
    "CREATE TABLE IF NOT EXISTS file (name TEXT PRIMARY KEY, text TEXT NOT NULL) WITHOUT ROWID",
    // `rule`: a number of the engine for the rule and its place in the files
    "CREATE TABLE IF NOT EXISTS alert (id INTEGER PRIMARY KEY, rule INTEGER NOT NULL, transition_id INTEGER NOT NULL, \
     definition TEXT NOT NULL, state TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS transition (id INTEGER PRIMARY KEY, uuid TEXT NOT NULL, alert INTEGER NOT NULL, node TEXT NOT NULL, \
     definition TEXT NOT NULL, record TEXT NOT NULL, sent_ms INTEGER, exit_code INTEGER)",
    "CREATE INDEX IF NOT EXISTS transition_uuid ON transition (uuid)",
    // The two tables above refer to it by its `uuid`.
    "CREATE TABLE IF NOT EXISTS definition (uuid TEXT PRIMARY KEY, record TEXT NOT NULL) WITHOUT ROWID",
    // `alert` is not always in the table of this name, because the end of one can wait too.
    "CREATE TABLE IF NOT EXISTS mail (alert INTEGER PRIMARY KEY, state TEXT NOT NULL)",
];

/// The file. There is one value for the life of the daemon.
pub(crate) struct Alerts {
    path: PathBuf,
    settings: Settings,
    /// It has its tables, and the daemon does not end yet. A reader that opened it earlier would keep it from getting the
    /// tables.
    is_readable: AtomicBool,
    /// When the log got a line about a statement that failed.
    told: Mutex<Option<Instant>>,
}

/// Whether [`Alerts::open`] makes the file when there is none.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    /// It does not.
    Existing,
    /// It does.
    Create,
}

/// A transition as the log has it.
pub(crate) struct Logged {
    /// What `the store` stored.
    pub(crate) record: String,
    /// When the script that sent the message ended, or 0.
    pub(crate) sent_ms: i64,
    /// What that script returned.
    pub(crate) exit_code: i64,
}

/// A transition to store.
pub(crate) struct Transition<'a> {
    /// The time in microseconds, or a later one if that is taken.
    pub(crate) id: i64,
    /// Its name for others.
    pub(crate) uuid: Uuid,
    /// The number of the alert.
    pub(crate) alert: u32,
    /// The UUID of the node, as a text.
    pub(crate) node: &'a str,
    /// What the rule said.
    pub(crate) definition: Uuid,
    /// All of it.
    pub(crate) record: &'a str,
}

impl Alerts {
    /// The one in this directory. Nothing is opened yet.
    pub(crate) fn new(directory: &Path, settings: Settings) -> Self {
        Self {
            path: directory.join("alerts.db"),
            settings,
            is_readable: AtomicBool::new(false),
            told: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Writes a line to the log, at most one a minute.
    fn failed(&self, what: &str, error: &rusqlite::Error) -> Failure {
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        if told.is_none_or(|told| told.elapsed() >= LOG_EVERY) {
            *told = Some(Instant::now());
            tracing::error!("SQL: alerts.db: {error}, in: {what}");
        }
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Failure::Damaged,
            _ => Failure::Failed,
        }
    }

    fn connect(&self, flags: OpenFlags) -> Result<Connection, Failure> {
        // a connection is for one thread at a time, so SQLite needs no lock of its own
        let flags = flags | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let open = || {
            let connection = Connection::open_with_flags(&self.path, flags)?;
            connection.busy_timeout(WAIT)?;
            connection.set_prepared_statement_cache_capacity(STATEMENTS);
            Ok(connection)
        };
        open().map_err(|error| self.failed("opening it", &error))
    }

    /// Opens it to write. What is committed stays also when the computer loses its power: people were told of it.
    pub(crate) fn open(self: &Arc<Self>, mode: Mode) -> Result<Store, Failure> {
        let found = fs::metadata(&self.path);
        let is_missing = found.is_err_and(|error| error.kind() == ErrorKind::NotFound);
        if mode == Mode::Existing && is_missing {
            return Err(Failure::Missing);
        }
        let connection =
            self.connect(OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)?;
        let store = Store {
            file: Arc::clone(self),
            connection,
        };
        store.prepare()?;
        self.is_readable.store(true, Ordering::Relaxed);
        Ok(store)
    }

    /// From now on nobody reads the log.
    pub(crate) fn end_readers(&self) {
        self.is_readable.store(false, Ordering::Relaxed);
    }

    /// Gives the file another name, so that the next [`open`](Self::open) makes a new one. `tell` gets what does not work.
    pub(crate) fn set_aside(&self, mut tell: impl FnMut(&str)) {
        let named = |end: &str| {
            let mut name = self.path.as_os_str().to_owned();
            name.push(end);
            PathBuf::from(name)
        };
        for end in ["", "-wal", "-shm"] {
            let (from, to) = (named(end), named(&format!(".bad{end}")));
            let _ = fs::remove_file(&to);
            if let Err(error) = fs::rename(&from, &to)
                && error.kind() != ErrorKind::NotFound
            {
                let (from, to) = (from.display(), to.display());
                tell(&format!("cannot rename {from} to {to}"));
            }
        }
    }

    /// Gives the transitions with these ids to `visit`, the newest first, until it says `false`. None if there is no database yet.
    pub(crate) fn transitions(
        &self,
        ids: RangeInclusive<i64>,
        visit: impl FnMut(Logged) -> bool,
    ) -> Result<(), Failure> {
        let sql = "SELECT record, sent_ms, exit_code FROM transition WHERE id BETWEEN ? AND ? ORDER BY id DESC";
        self.log(sql, (ids.start(), ids.end()), visit)
    }

    /// Gives the transition with this name to `visit`, if there is one.
    pub(crate) fn transition(
        &self,
        uuid: Uuid,
        mut visit: impl FnMut(Logged),
    ) -> Result<(), Failure> {
        let sql = "SELECT record, sent_ms, exit_code FROM transition WHERE uuid = ?";
        self.log(sql, [uuid.to_string()], |logged| {
            visit(logged);
            true
        })
    }

    /// What a rule said.
    pub(crate) fn definition(&self, uuid: Uuid) -> Result<Option<String>, Failure> {
        let mut found = None;
        let sql = "SELECT record FROM definition WHERE uuid = ?";
        self.read(sql, [uuid.to_string()], |row| {
            found = text(row, 0);
            true
        })?;
        Ok(found)
    }

    fn log(
        &self,
        sql: &'static str,
        values: impl Params,
        mut visit: impl FnMut(Logged) -> bool,
    ) -> Result<(), Failure> {
        self.read(sql, values, |row| {
            let (record, numbers) = (text(row, 0), [1, 2].map(|at| number(row, at)));
            let (Some(record), [Some(sent_ms), Some(exit_code)]) = (record, numbers) else {
                return true;
            };
            visit(Logged {
                record,
                sent_ms,
                exit_code,
            })
        })
    }

    fn read(
        &self,
        sql: &'static str,
        values: impl Params,
        visit: impl FnMut(&Row<'_>) -> bool,
    ) -> Result<(), Failure> {
        if !self.is_readable.load(Ordering::Relaxed) {
            return Ok(());
        }
        let connection = self.connect(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        each(&connection, sql, values, visit).map_err(|error| self.failed(sql, &error))
    }
}

/// Gives each row to `visit`, until it says false.
fn each(
    connection: &Connection,
    sql: &str,
    values: impl Params,
    mut visit: impl FnMut(&Row<'_>) -> bool,
) -> rusqlite::Result<()> {
    let mut statement = connection.prepare_cached(sql)?;
    let mut rows = statement.query(values)?;
    while let Some(row) = rows.next()? {
        if !visit(row) {
            break;
        }
    }
    Ok(())
}

/// `alerts.db`, open to write.
pub(crate) struct Store {
    file: Arc<Alerts>,
    connection: Connection,
}

impl Store {
    fn run(&self, sql: &str, values: impl Params) -> Result<(), Failure> {
        let run = || {
            let mut statement = self.connection.prepare_cached(sql)?;
            let mut rows = statement.query(values)?;
            while rows.next()?.is_some() {}
            Ok(())
        };
        run().map_err(|error| self.file.failed(sql, &error))
    }

    /// The pragmas in the order of C, and the tables.
    fn prepare(&self) -> Result<(), Failure> {
        let settings = &self.file.settings;
        for (name, value) in [
            // before the first table, or it has no effect
            ("auto_vacuum", settings.auto_vacuum.clone()),
            ("synchronous", "FULL".into()),
            ("journal_mode", settings.journal_mode.clone()),
            ("temp_store", settings.temp_store.clone()),
            (
                "journal_size_limit",
                settings.journal_size_limit.to_string(),
            ),
            ("cache_size", settings.cache_size.to_string()),
            ("user_version", VERSION.to_string()),
            ("optimize", "0x10002".into()),
        ] {
            let sql = format!("PRAGMA {name}={value}");
            let run = self.connection.execute_batch(&sql);
            run.map_err(|error| self.file.failed(&sql, &error))?;
        }
        TABLES.iter().try_for_each(|sql| self.run(sql, []))
    }

    /// The names and texts of the rule files.
    pub(crate) fn files(&self) -> Result<Vec<(String, String)>, Failure> {
        let read = |row: &Row<'_>| text(row, 0).zip(text(row, 1));
        self.all("SELECT name, text FROM file", read)
    }

    /// The highest id, or 0.
    pub(crate) fn last_transition(&self) -> Result<i64, Failure> {
        let read = |row: &Row<'_>| number(row, 0);
        let found = self.all("SELECT COALESCE(MAX(id), 0) FROM transition", read)?;
        Ok(found.first().copied().unwrap_or_default())
    }

    /// The rule and the state of each alert.
    pub(crate) fn alerts(&self) -> Result<Vec<(u64, String)>, Failure> {
        let read = |row: &Row<'_>| number(row, 0).zip(text(row, 1));
        let found = self.all("SELECT rule, state FROM alert ORDER BY id", read)?;
        let found = found.into_iter();
        Ok(found
            .map(|(rule, state)| (rule.cast_unsigned(), state))
            .collect())
    }

    /// The alert and the state of each mail.
    pub(crate) fn mails(&self) -> Result<Vec<(i64, String)>, Failure> {
        let read = |row: &Row<'_>| number(row, 0).zip(text(row, 1));
        self.all("SELECT alert, state FROM mail", read)
    }

    /// What the rules know, apart from their alerts.
    pub(crate) fn rules(&self) -> Result<Option<String>, Failure> {
        let read = |row: &Row<'_>| text(row, 0);
        let found = self.all("SELECT value FROM state WHERE name = 'rules'", read)?;
        Ok(found.into_iter().next())
    }

    fn all<T>(
        &self,
        sql: &'static str,
        read: impl Fn(&Row<'_>) -> Option<T>,
    ) -> Result<Vec<T>, Failure> {
        let mut found = Vec::new();
        each(&self.connection, sql, [], |row| {
            found.extend(read(row));
            true
        })
        .map_err(|error| self.file.failed(sql, &error))?;
        Ok(found)
    }

    /// All that `change` does is stored when this returns `Ok`, and otherwise nothing.
    pub(crate) fn write(
        &mut self,
        change: impl FnOnce(&Change<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        // `&mut self` keeps a second one out, as the function without a check says.
        let begun = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate);
        let transaction = begun.map_err(|error| self.file.failed("BEGIN IMMEDIATE", &error))?;
        change(&Change(self))?;
        let done = transaction.commit();
        done.map_err(|error| self.file.failed("COMMIT", &error))
    }
}

/// A transaction.
pub(crate) struct Change<'a>(&'a Store);

impl Change<'_> {
    /// Deletes all alerts and mails.
    pub(crate) fn forget_alerts(&self) -> Result<(), Failure> {
        self.0.run("DELETE FROM alert", [])?;
        self.0.run("DELETE FROM mail", [])
    }

    /// `transition`: the last one, or 0.
    pub(crate) fn put_alert(
        &self,
        id: u32,
        rule: u64,
        transition: i64,
        definition: Uuid,
        state: &str,
    ) -> Result<(), Failure> {
        self.0.run(
            "INSERT OR REPLACE INTO alert (id, rule, transition_id, definition, state) VALUES (?, ?, ?, ?, ?)",
            params![id, rule.cast_signed(), transition, definition.to_string(), state],
        )
    }

    /// Its transitions stay.
    pub(crate) fn delete_alert(&self, id: u32) -> Result<(), Failure> {
        self.0.run("DELETE FROM alert WHERE id = ?", [id])
    }

    /// What a rule says. One that is there stays as it is.
    pub(crate) fn put_definition(&self, uuid: Uuid, record: &str) -> Result<(), Failure> {
        self.0.run(
            "INSERT OR IGNORE INTO definition (uuid, record) VALUES (?, ?)",
            (uuid.to_string(), record),
        )
    }

    /// Replaces the one with the same id: a commit that failed can be in the file all the same, and is repeated.
    pub(crate) fn put_transition(&self, new: &Transition<'_>) -> Result<(), Failure> {
        self.0.run(
            "INSERT OR REPLACE INTO transition (id, uuid, alert, node, definition, record) VALUES (?, ?, ?, ?, ?, ?)",
            params![
                new.id,
                new.uuid.to_string(),
                new.alert,
                new.node,
                new.definition.to_string(),
                new.record
            ],
        )
    }

    /// The script that sent the message of a transition ended.
    pub(crate) fn note_sent(
        &self,
        transition: i64,
        time_ms: i64,
        exit_code: i32,
    ) -> Result<(), Failure> {
        self.0.run(
            "UPDATE transition SET sent_ms = ?, exit_code = ? WHERE id = ?",
            (time_ms, exit_code, transition),
        )
    }

    /// What people know of an alert, and what waits for them.
    pub(crate) fn put_mail(&self, alert: u32, state: &str) -> Result<(), Failure> {
        self.0.run(
            "INSERT OR REPLACE INTO mail (alert, state) VALUES (?, ?)",
            (alert, state),
        )
    }

    /// People know all of an alert that ended.
    pub(crate) fn delete_mail(&self, alert: u32) -> Result<(), Failure> {
        self.0.run("DELETE FROM mail WHERE alert = ?", [alert])
    }

    /// The rule files in use, in place of all others.
    pub(crate) fn put_files<'a>(
        &self,
        files: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<(), Failure> {
        self.0.run("DELETE FROM file", [])?;
        let sql = "INSERT INTO file (name, text) VALUES (?, ?)";
        files.into_iter().try_for_each(|file| self.0.run(sql, file))
    }

    /// See [`Store::rules`].
    pub(crate) fn put_rules(&self, state: &str) -> Result<(), Failure> {
        self.0.run(
            "INSERT OR REPLACE INTO state (name, value) VALUES ('rules', ?)",
            [state],
        )
    }

    /// Deletes the transitions before this id, and the definitions that nothing needs any more. The last transition of an alert that is
    /// still there stays.
    pub(crate) fn delete_before(&self, transition: i64) -> Result<(), Failure> {
        self.0.run(
            "DELETE FROM transition WHERE id < ? AND id NOT IN (SELECT transition_id FROM alert)",
            [transition],
        )?;
        self.0.run(
            "DELETE FROM definition WHERE uuid NOT IN (SELECT definition FROM alert UNION SELECT definition FROM transition)",
            [],
        )
    }
}

#[cfg(test)]
mod tests;
