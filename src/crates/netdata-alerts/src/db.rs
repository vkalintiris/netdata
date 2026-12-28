// SPDX-License-Identifier: GPL-3.0-or-later
//! `alerts.db`, through the SQLite of the Agent. `store.rs` writes it, and `log.rs` reads it for the API. And the database of the
//! Agent, for `cloud.rs`.
use crate::interface as c;
use netdata_health::{
    SqlEnd,
    sql::{Prepared, Row, Value},
    told::error_of_rules,
};
use netdata_health_engine::files::as_path;
use std::{
    ffi::{CString, c_int, c_void},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::OnceLock,
};

unsafe extern "C" {
    /// Of SQLite. Takes back what is not committed.
    fn sqlite3_close_v2(connection: *mut c_void) -> c_int;
}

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

fn done(end: SqlEnd) -> Result<(), Trouble> {
    match end {
        SqlEnd::Done => Ok(()),
        SqlEnd::Damaged => Err(Trouble::Damaged),
        SqlEnd::Failed => Err(Trouble::Failed),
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

/// A connection, for one thread at a time.
pub(crate) struct Db {
    connection: *mut c_void,
    is_of_agent: bool,
}

// SAFETY: SQLite does not care which thread uses it, and one at a time does.
unsafe impl Send for Db {}

impl Drop for Db {
    fn drop(&mut self) {
        if !self.is_of_agent {
            // SAFETY: it is open, and not used again.
            unsafe { sqlite3_close_v2(self.connection) };
        }
    }
}

/// A statement that can run several times.
pub(crate) struct Statement<'a>(Prepared<'a>);

impl Statement<'_> {
    pub(crate) fn run(&self, values: &[Value<'_>]) -> Result<(), Trouble> {
        done(self.0.run_while(values, |_| true))
    }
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
        let mut connection = null_mut();
        // SAFETY: the name and the place for the answer are valid for the call.
        done(unsafe { c::nd_alerts_db_open(name.as_ptr(), mode == Mode::Read, &mut connection) })?;
        Ok(Self {
            connection,
            is_of_agent: false,
        })
    }

    /// Not `alerts.db`, but the database of the Agent. All threads share it, so there MUST NOT be a transaction.
    pub(crate) fn of_agent() -> Result<Self, Trouble> {
        // SAFETY: it has no conditions.
        let connection = unsafe { c::nd_alerts_db_of_agent() };
        if connection.is_null() {
            return Err(Trouble::Failed);
        }
        Ok(Self {
            connection,
            is_of_agent: true,
        })
    }

    pub(crate) fn prepare(&self, sql: &'static str) -> Statement<'_> {
        // SAFETY: the connection is open as long as the value, which one thread at a time uses.
        Statement(unsafe { Prepared::on(self.connection, sql) })
    }

    pub(crate) fn run(&self, sql: &'static str, values: &[Value<'_>]) -> Result<(), Trouble> {
        self.prepare(sql).run(values)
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
        done(self.prepare(sql).0.run_while(values, visit))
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
