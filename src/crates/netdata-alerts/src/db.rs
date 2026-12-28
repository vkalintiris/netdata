// SPDX-License-Identifier: GPL-3.0-or-later
//! `alerts.db`, through the SQLite of the Agent. `store.rs` writes it, and `log.rs` reads it for the API. And the database of the
//! Agent, for `cloud.rs`.
use netdata_agent::sql::{Connection, Prepared, Row, SqlError, Statement, Value};
use netdata_health::told::error_of_rules;
use netdata_health_engine::files::as_path;
use std::{
    ffi::CString,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::OnceLock,
};

static FILE: OnceLock<PathBuf> = OnceLock::new();

/// Says in which directory it is. Only the first call counts, and comes before all others.
pub(crate) fn set_directory(directory: &[u8]) {
    FILE.get_or_init(|| as_path(directory).join("alerts.db"));
}

fn file() -> &'static Path {
    FILE.get().expect("the directory is known")
}

/// Why something with a database did not work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Trouble {
    /// There is no such file.
    Missing,
    /// The content is broken, and no repetition helps.
    Damaged,
    /// It may work later, for example when the disk has space again.
    Failed,
}

impl From<SqlError> for Trouble {
    fn from(error: SqlError) -> Self {
        match error {
            SqlError::Damaged => Self::Damaged,
            SqlError::Failed => Self::Failed,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    /// Only to read, beside the one that writes.
    Read,
    Write,
    /// To write, also when there is no file yet.
    Create,
}

/// A database, for one thread at a time.
pub(crate) enum Db {
    /// `alerts.db`.
    Own(Connection),
    /// That of the Agent. All threads share it, so there MUST NOT be a transaction.
    OfAgent,
}

impl Db {
    pub(crate) fn open(mode: Mode) -> Result<Self, Trouble> {
        let file = file();
        let is_missing = || {
            let found = fs::metadata(file);
            found.is_err_and(|error| error.kind() == ErrorKind::NotFound)
        };
        if mode != Mode::Create && is_missing() {
            return Err(Trouble::Missing);
        }
        let name = CString::new(file.as_os_str().as_encoded_bytes());
        let name = name.map_err(|_| Trouble::Failed)?;
        let connection = match mode {
            Mode::Read => Connection::read(&name),
            Mode::Write | Mode::Create => Connection::write(&name),
        };
        Ok(Self::Own(connection?))
    }

    pub(crate) fn prepare(&self, sql: &'static str) -> Prepared<'_> {
        match self {
            Self::Own(connection) => connection.prepare(sql),
            Self::OfAgent => Prepared::new(&Statement::new(sql)),
        }
    }

    pub(crate) fn run(&self, sql: &'static str, values: &[Value<'_>]) -> Result<(), Trouble> {
        Ok(self.prepare(sql).run_only(values)?)
    }

    /// Gives each row of the answer to `visit`.
    pub(crate) fn each(
        &self,
        sql: &'static str,
        values: &[Value<'_>],
        mut visit: impl FnMut(&Row<'_>),
    ) -> Result<(), Trouble> {
        self.each_while(sql, values, |row| {
            visit(row);
            true
        })
    }

    /// The same, until the visitor says `false`.
    pub(crate) fn each_while(
        &self,
        sql: &'static str,
        values: &[Value<'_>],
        visit: impl FnMut(&Row<'_>) -> bool,
    ) -> Result<(), Trouble> {
        Ok(self.prepare(sql).run_while(values, visit)?)
    }
}

pub(crate) fn text(text: &str) -> Value<'_> {
    Value::empty_or_text(text.as_bytes())
}

/// Gives `alerts.db` another name, so that the next open makes a new one.
pub(crate) fn set_aside() {
    let named = |end: &str| {
        let mut name = file().as_os_str().to_owned();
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
            error_of_rules(&format!("cannot rename {from} to {to}"));
        }
    }
}
