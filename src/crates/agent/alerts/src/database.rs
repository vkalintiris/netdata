// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-database/src/alerts.rs at 5e09cda807, with what it used of connection.rs, work.rs, loose.rs and failure.rs.
// Changed: the connections are those of nd-sqlite, with its `[sqlite]` settings, counters and marker of damage.
//! `alerts.db`: the alerts of `alerts.d` with their mails, rule files and log of transitions.
//!
//! The records are JSON. Here they are texts, and only what a question needs is a column. One thread writes, and any number
//! of threads read the log meanwhile.
use nd_sqlite::{
    Config, Conn, Counters, Database, Location, Settings,
    rusqlite::{self, ErrorCode, Params, Row, params, types::ValueRef},
};
use std::{
    fs,
    io::ErrorKind,
    ops::{ControlFlow, RangeInclusive},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

/// A full disk would fill the log.
const LOG_EVERY: Duration = Duration::from_secs(60);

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
    config: Config,
    /// It was opened or read, and the daemon does not end yet. A reader that opened it earlier would keep it from getting
    /// the tables.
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
    pub(crate) fn new(directory: &Path, settings: Settings, counters: Arc<Counters>) -> Self {
        Self {
            path: directory.join("alerts.db"),
            config: Config {
                location: Location::Directory(directory.into()),
                settings,
                counters,
            },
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

    /// Opens it to write. What is committed stays also when the computer loses its power: people were told of it.
    pub(crate) fn open(self: &Arc<Self>, mode: Mode) -> Result<Store, Failure> {
        let found = fs::metadata(&self.path);
        let is_missing = found.is_err_and(|error| error.kind() == ErrorKind::NotFound);
        if mode == Mode::Existing && is_missing {
            return Err(Failure::Missing);
        }
        let database = nd_sqlite::open_alerts(&self.config, &TABLES)
            .map_err(|error| self.failed("opening it", &error))?;
        self.is_readable.store(true, Ordering::Relaxed);
        Ok(Store {
            file: Arc::clone(self),
            database,
        })
    }

    /// Opens it to read only, for when it cannot be written. Missing also when it has no tables yet.
    pub(crate) fn read_only(self: &Arc<Self>) -> Result<Reader, Failure> {
        let found = fs::metadata(&self.path);
        if found.is_err_and(|error| error.kind() == ErrorKind::NotFound) {
            return Err(Failure::Missing);
        }
        let reader = Reader {
            file: Arc::clone(self),
            conn: self.connect()?,
        };
        let tables = "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'state'";
        let mut has_tables = false;
        reader.each(tables, &mut |_| {
            has_tables = true;
            true
        })?;
        if !has_tables {
            return Err(Failure::Missing);
        }
        self.is_readable.store(true, Ordering::Relaxed);
        Ok(reader)
    }

    fn connect(&self) -> Result<Conn, Failure> {
        nd_sqlite::open_alerts_reader(&self.config)
            .map_err(|error| self.failed("opening it", &error))
    }

    /// From now on nobody reads the log.
    pub(crate) fn end_readers(&self) {
        self.is_readable.store(false, Ordering::Relaxed);
    }

    /// Gives the file another name, so that the next [`open`](Self::open) makes a new one. `tell` gets what does not work.
    pub(crate) fn set_aside(&self, mut tell: impl FnMut(&str)) {
        let Some(directory) = self.path.parent() else {
            return;
        };
        for (from, error) in nd_sqlite::set_alerts_aside(directory) {
            tell(&format!("cannot rename {}: {error}", from.display()));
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
        let conn = self.connect()?;
        each(&conn, sql, values, visit).map_err(|error| self.failed(sql, &error))
    }
}

/// Gives each row to `visit`, until it says false.
fn each(
    conn: &Conn,
    sql: &str,
    values: impl Params,
    mut visit: impl FnMut(&Row<'_>) -> bool,
) -> rusqlite::Result<()> {
    conn.query(sql, values, |row| match visit(row) {
        true => ControlFlow::Continue(()),
        false => ControlFlow::Break(()),
    })
}

/// `alerts.db`, open to write.
pub(crate) struct Store {
    file: Arc<Alerts>,
    database: Database,
}

/// `alerts.db`, open to read only.
pub(crate) struct Reader {
    file: Arc<Alerts>,
    conn: Conn,
}

/// What the state of the rules is read from.
pub(crate) trait Source {
    /// Gives each row of the answer to `visit`, until it says false.
    fn each(
        &self,
        sql: &'static str,
        visit: &mut dyn FnMut(&Row<'_>) -> bool,
    ) -> Result<(), Failure>;

    /// The names and texts of the rule files.
    fn files(&self) -> Result<Vec<(String, String)>, Failure> {
        let read = |row: &Row<'_>| text(row, 0).zip(text(row, 1));
        all(self, "SELECT name, text FROM file", read)
    }

    /// The highest id, or 0.
    fn last_transition(&self) -> Result<i64, Failure> {
        let read = |row: &Row<'_>| number(row, 0);
        let found = all(self, "SELECT COALESCE(MAX(id), 0) FROM transition", read)?;
        Ok(found.first().copied().unwrap_or_default())
    }

    /// The rule and the state of each alert.
    fn alerts(&self) -> Result<Vec<(u64, String)>, Failure> {
        let read = |row: &Row<'_>| number(row, 0).zip(text(row, 1));
        let found = all(self, "SELECT rule, state FROM alert ORDER BY id", read)?;
        let found = found.into_iter();
        Ok(found
            .map(|(rule, state)| (rule.cast_unsigned(), state))
            .collect())
    }

    /// The alert and the state of each mail.
    fn mails(&self) -> Result<Vec<(i64, String)>, Failure> {
        let read = |row: &Row<'_>| number(row, 0).zip(text(row, 1));
        all(self, "SELECT alert, state FROM mail", read)
    }

    /// What the rules know, apart from their alerts.
    fn rules(&self) -> Result<Option<String>, Failure> {
        let read = |row: &Row<'_>| text(row, 0);
        let found = all(self, "SELECT value FROM state WHERE name = 'rules'", read)?;
        Ok(found.into_iter().next())
    }
}

fn all<T>(
    source: &(impl Source + ?Sized),
    sql: &'static str,
    read: impl Fn(&Row<'_>) -> Option<T>,
) -> Result<Vec<T>, Failure> {
    let mut found = Vec::new();
    source.each(sql, &mut |row| {
        found.extend(read(row));
        true
    })?;
    Ok(found)
}

impl Source for Reader {
    fn each(
        &self,
        sql: &'static str,
        visit: &mut dyn FnMut(&Row<'_>) -> bool,
    ) -> Result<(), Failure> {
        each(&self.conn, sql, [], visit).map_err(|error| self.file.failed(sql, &error))
    }
}

impl Source for Store {
    fn each(
        &self,
        sql: &'static str,
        visit: &mut dyn FnMut(&Row<'_>) -> bool,
    ) -> Result<(), Failure> {
        let conn = self.database.lock().map_err(|_| Failure::Failed)?;
        each(&conn, sql, [], visit).map_err(|error| self.file.failed(sql, &error))
    }
}

/// Rolls back a transaction that did not end.
struct Unfinished<'a>(&'a Conn);

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        if !self.0.raw().is_autocommit() {
            // a failure is in the log of the first one
            let _ = self.0.execute("ROLLBACK", []);
        }
    }
}

impl Store {
    /// All that `change` does is stored when this returns `Ok`, and otherwise nothing.
    pub(crate) fn write(
        &mut self,
        change: impl FnOnce(&Change<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let conn = self.database.lock().map_err(|_| Failure::Failed)?;
        let change_of = Change {
            file: &self.file,
            conn: &conn,
        };
        change_of.run("BEGIN IMMEDIATE", [])?;
        let _unfinished = Unfinished(&conn);
        change(&change_of)?;
        change_of.run("COMMIT", [])
    }
}

/// A transaction.
pub(crate) struct Change<'a> {
    file: &'a Alerts,
    conn: &'a Conn,
}

/// Where the alerts and mails that were never read go, out of the way of those of now.
const KEEP_UNREAD: [&str; 7] = [
    "CREATE TABLE IF NOT EXISTS alert_unread AS SELECT * FROM alert WHERE 0",
    "INSERT INTO alert_unread SELECT * FROM alert",
    "DELETE FROM alert",
    "CREATE TABLE IF NOT EXISTS mail_unread AS SELECT * FROM mail WHERE 0",
    "INSERT INTO mail_unread SELECT * FROM mail",
    "DELETE FROM mail",
    "INSERT OR REPLACE INTO state (name, value) SELECT 'rules_unread', value FROM state WHERE name = 'rules'",
];

impl Change<'_> {
    fn run(&self, sql: &str, values: impl Params) -> Result<(), Failure> {
        let run = self.conn.query(sql, values, |_| ControlFlow::Continue(()));
        run.map_err(|error| self.file.failed(sql, &error))
    }

    /// Moves all alerts and mails that are there out of use. Nothing is deleted: a person can look at them.
    pub(crate) fn keep_unread(&self) -> Result<(), Failure> {
        KEEP_UNREAD.iter().try_for_each(|sql| self.run(sql, []))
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
        self.run(
            "INSERT OR REPLACE INTO alert (id, rule, transition_id, definition, state) VALUES (?, ?, ?, ?, ?)",
            params![id, rule.cast_signed(), transition, definition.to_string(), state],
        )
    }

    /// Its transitions stay.
    pub(crate) fn delete_alert(&self, id: u32) -> Result<(), Failure> {
        self.run("DELETE FROM alert WHERE id = ?", [id])
    }

    /// What a rule says. One that is there stays as it is.
    pub(crate) fn put_definition(&self, uuid: Uuid, record: &str) -> Result<(), Failure> {
        self.run(
            "INSERT OR IGNORE INTO definition (uuid, record) VALUES (?, ?)",
            (uuid.to_string(), record),
        )
    }

    /// Replaces the one with the same id: a commit that failed can be in the file all the same, and is repeated.
    pub(crate) fn put_transition(&self, new: &Transition<'_>) -> Result<(), Failure> {
        self.run(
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
        self.run(
            "UPDATE transition SET sent_ms = ?, exit_code = ? WHERE id = ?",
            (time_ms, exit_code, transition),
        )
    }

    /// What people know of an alert, and what waits for them.
    pub(crate) fn put_mail(&self, alert: u32, state: &str) -> Result<(), Failure> {
        self.run(
            "INSERT OR REPLACE INTO mail (alert, state) VALUES (?, ?)",
            (alert, state),
        )
    }

    /// People know all of an alert that ended.
    pub(crate) fn delete_mail(&self, alert: u32) -> Result<(), Failure> {
        self.run("DELETE FROM mail WHERE alert = ?", [alert])
    }

    /// The rule files in use, in place of all others.
    pub(crate) fn put_files<'a>(
        &self,
        files: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<(), Failure> {
        self.run("DELETE FROM file", [])?;
        let sql = "INSERT INTO file (name, text) VALUES (?, ?)";
        files.into_iter().try_for_each(|file| self.run(sql, file))
    }

    /// See [`Source::rules`].
    pub(crate) fn put_rules(&self, state: &str) -> Result<(), Failure> {
        self.run(
            "INSERT OR REPLACE INTO state (name, value) VALUES ('rules', ?)",
            [state],
        )
    }

    /// Deletes the transitions before this id, and the definitions that nothing needs any more. The last transition of an alert that is
    /// still there stays.
    pub(crate) fn delete_before(&self, transition: i64) -> Result<(), Failure> {
        self.run(
            "DELETE FROM transition WHERE id < ? AND id NOT IN (SELECT transition_id FROM alert)",
            [transition],
        )?;
        self.run(
            "DELETE FROM definition WHERE uuid NOT IN (SELECT definition FROM alert UNION SELECT definition FROM transition)",
            [],
        )
    }
}

#[cfg(test)]
mod tests;
