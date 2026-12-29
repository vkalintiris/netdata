// SPDX-License-Identifier: GPL-3.0-or-later
//! `alerts.db`: the alerts of `alerts.d` with their mails, rule files and log of transitions.
//!
//! The crate `netdata-alerts` writes and reads the records, which are JSON. Here they are texts, and only what a question needs is a
//! column. One thread writes, and any number of threads read the log meanwhile.
use crate::{
    connection::{File, Writer},
    failure::Failure,
    loose,
    work::Work,
};
use rusqlite::{Params, Row, params};
use std::{
    fs,
    io::ErrorKind,
    ops::RangeInclusive,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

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

/// The file. There is one value for the life of the Agent.
pub struct Alerts {
    file: Arc<File>,
    /// It has its tables, and the Agent does not end yet. A reader that opened it earlier would keep it from getting the tables.
    is_readable: AtomicBool,
}

/// Whether [`Alerts::open`] makes the file when there is none.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    /// It does not.
    Existing,
    /// It does.
    Create,
}

/// A transition as the log has it.
pub struct Logged {
    /// What `netdata-alerts` stored.
    pub record: String,
    /// When the script that sent the message ended, or 0.
    pub sent_ms: i64,
    /// What that script returned.
    pub exit_code: i64,
}

/// A transition to store.
pub struct Transition<'a> {
    /// The time in microseconds, or a later one if that is taken.
    pub id: i64,
    /// Its name for others.
    pub uuid: Uuid,
    /// The number of the alert.
    pub alert: u32,
    /// The UUID of the node, as a text.
    pub node: &'a str,
    /// What the rule said.
    pub definition: Uuid,
    /// All of it.
    pub record: &'a str,
}

impl Alerts {
    /// The one in this directory. Nothing is opened yet.
    pub fn new(directory: &Path) -> Self {
        Self {
            file: File::new(directory.join("alerts.db")),
            is_readable: AtomicBool::new(false),
        }
    }

    /// Opens it to write. What is committed stays also when the computer loses its power: people were told of it.
    pub fn open(&self, mode: Mode) -> Result<Store, Failure> {
        let found = fs::metadata(self.file.path());
        let is_missing = found.is_err_and(|error| error.kind() == ErrorKind::NotFound);
        if mode == Mode::Existing && is_missing {
            return Err(Failure::Missing);
        }
        let writer = self.file.write()?;
        writer.set_up(VERSION, Some("FULL"))?;
        let work = writer.work();
        TABLES.iter().try_for_each(|sql| work.run(sql, []))?;
        drop(work);
        self.is_readable.store(true, Ordering::Relaxed);
        Ok(Store(writer))
    }

    /// From now on nobody reads the log.
    pub fn end_readers(&self) {
        self.is_readable.store(false, Ordering::Relaxed);
    }

    /// Gives the file another name, so that the next [`open`](Self::open) makes a new one. `tell` gets what does not work.
    pub fn set_aside(&self, mut tell: impl FnMut(&str)) {
        let named = |end: &str| {
            let mut name = self.file.path().as_os_str().to_owned();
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
    pub fn transitions(
        &self,
        ids: RangeInclusive<i64>,
        visit: impl FnMut(Logged) -> bool,
    ) -> Result<(), Failure> {
        let sql = "SELECT record, sent_ms, exit_code FROM transition WHERE id BETWEEN ? AND ? ORDER BY id DESC";
        self.log(sql, (ids.start(), ids.end()), visit)
    }

    /// Gives the transition with this name to `visit`, if there is one.
    pub fn transition(&self, uuid: Uuid, mut visit: impl FnMut(Logged)) -> Result<(), Failure> {
        let sql = "SELECT record, sent_ms, exit_code FROM transition WHERE uuid = ?";
        self.log(sql, [uuid.to_string()], |logged| {
            visit(logged);
            true
        })
    }

    /// What a rule said.
    pub fn definition(&self, uuid: Uuid) -> Result<Option<String>, Failure> {
        let mut found = None;
        let sql = "SELECT record FROM definition WHERE uuid = ?";
        self.read(sql, [uuid.to_string()], |row| {
            found = loose::text(row, 0);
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
            let (text, numbers) = (loose::text(row, 0), [1, 2].map(|at| loose::number(row, at)));
            let (Some(record), [Some(sent_ms), Some(exit_code)]) = (text, numbers) else {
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
        let reader = self.file.read()?;
        reader.work().each(sql, values, visit)
    }
}

/// `alerts.db`, open to write.
pub struct Store(Writer);

impl Store {
    /// The names and texts of the rule files.
    pub fn files(&self) -> Result<Vec<(String, String)>, Failure> {
        let read = |row: &Row<'_>| loose::text(row, 0).zip(loose::text(row, 1));
        self.all("SELECT name, text FROM file", read)
    }

    /// The highest id, or 0.
    pub fn last_transition(&self) -> Result<i64, Failure> {
        let read = |row: &Row<'_>| loose::number(row, 0);
        let found = self.all("SELECT COALESCE(MAX(id), 0) FROM transition", read)?;
        Ok(found.first().copied().unwrap_or_default())
    }

    /// The rule and the state of each alert.
    pub fn alerts(&self) -> Result<Vec<(u64, String)>, Failure> {
        let read = |row: &Row<'_>| loose::number(row, 0).zip(loose::text(row, 1));
        let found = self.all("SELECT rule, state FROM alert ORDER BY id", read)?;
        let found = found.into_iter();
        Ok(found
            .map(|(rule, state)| (rule.cast_unsigned(), state))
            .collect())
    }

    /// The alert and the state of each mail.
    pub fn mails(&self) -> Result<Vec<(i64, String)>, Failure> {
        let read = |row: &Row<'_>| loose::number(row, 0).zip(loose::text(row, 1));
        self.all("SELECT alert, state FROM mail", read)
    }

    /// What the rules know, apart from their alerts.
    pub fn rules(&self) -> Result<Option<String>, Failure> {
        let read = |row: &Row<'_>| loose::text(row, 0);
        let found = self.all("SELECT value FROM state WHERE name = 'rules'", read)?;
        Ok(found.into_iter().next())
    }

    fn all<T>(
        &self,
        sql: &'static str,
        read: impl Fn(&Row<'_>) -> Option<T>,
    ) -> Result<Vec<T>, Failure> {
        let mut found = Vec::new();
        self.0.work().each(sql, [], |row| {
            found.extend(read(row));
            true
        })?;
        Ok(found)
    }

    /// All that `change` does is stored when this returns `Ok`, and otherwise nothing.
    pub fn write(
        &mut self,
        change: impl FnOnce(&Change<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        self.0.write(|work| change(&Change(work)))
    }
}

/// A transaction.
pub struct Change<'a>(&'a Work<'a>);

impl Change<'_> {
    /// Deletes all alerts and mails.
    pub fn forget_alerts(&self) -> Result<(), Failure> {
        self.0.run("DELETE FROM alert", [])?;
        self.0.run("DELETE FROM mail", [])
    }

    /// `transition`: the last one, or 0.
    pub fn put_alert(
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
    pub fn delete_alert(&self, id: u32) -> Result<(), Failure> {
        self.0.run("DELETE FROM alert WHERE id = ?", [id])
    }

    /// What a rule says. One that is there stays as it is.
    pub fn put_definition(&self, uuid: Uuid, record: &str) -> Result<(), Failure> {
        self.0.run(
            "INSERT OR IGNORE INTO definition (uuid, record) VALUES (?, ?)",
            (uuid.to_string(), record),
        )
    }

    /// Replaces the one with the same id: a commit that failed can be in the file all the same, and is repeated.
    pub fn put_transition(&self, new: &Transition<'_>) -> Result<(), Failure> {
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
    pub fn note_sent(&self, transition: i64, time_ms: i64, exit_code: i32) -> Result<(), Failure> {
        self.0.run(
            "UPDATE transition SET sent_ms = ?, exit_code = ? WHERE id = ?",
            (time_ms, exit_code, transition),
        )
    }

    /// What people know of an alert, and what waits for them.
    pub fn put_mail(&self, alert: u32, state: &str) -> Result<(), Failure> {
        self.0.run(
            "INSERT OR REPLACE INTO mail (alert, state) VALUES (?, ?)",
            (alert, state),
        )
    }

    /// People know all of an alert that ended.
    pub fn delete_mail(&self, alert: u32) -> Result<(), Failure> {
        self.0.run("DELETE FROM mail WHERE alert = ?", [alert])
    }

    /// The rule files in use, in place of all others.
    pub fn put_files<'a>(
        &self,
        files: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<(), Failure> {
        self.0.run("DELETE FROM file", [])?;
        let sql = "INSERT INTO file (name, text) VALUES (?, ?)";
        files.into_iter().try_for_each(|file| self.0.run(sql, file))
    }

    /// See [`Store::rules`].
    pub fn put_rules(&self, state: &str) -> Result<(), Failure> {
        self.0.run(
            "INSERT OR REPLACE INTO state (name, value) VALUES ('rules', ?)",
            [state],
        )
    }

    /// Deletes the transitions before this id, and the definitions that nothing needs any more. The last transition of an alert that is
    /// still there stays.
    pub fn delete_before(&self, transition: i64) -> Result<(), Failure> {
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
