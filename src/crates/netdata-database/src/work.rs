// SPDX-License-Identifier: GPL-3.0-or-later
//! The one way to run statements.
use crate::{
    connection::File,
    failure::Failure,
    told::{SqlCounts, count_sql},
};
use rusqlite::{Connection, Error, ErrorCode, Params, Row};
use std::cell::RefCell;

/// Runs statements on a connection, says in the log what fails, and counts for the charts of the Agent.
pub(crate) struct Work<'a> {
    file: &'a File,
    connection: &'a Connection,
    counts: RefCell<SqlCounts>,
}

impl<'a> Work<'a> {
    pub(crate) fn new(file: &'a File, connection: &'a Connection) -> Self {
        Self {
            file,
            connection,
            counts: RefCell::default(),
        }
    }

    /// For a statement that has no answer, or one that nobody needs.
    pub(crate) fn run(&self, sql: &'static str, values: impl Params) -> Result<(), Failure> {
        self.each(sql, values, |_| true)
    }

    /// Gives the rows of the answer to `visit`, until it says `false`. A statement that writes MUST be read to the end: only then is
    /// it known whether it worked.
    pub(crate) fn each(
        &self,
        sql: &'static str,
        values: impl Params,
        mut visit: impl FnMut(&Row<'_>) -> bool,
    ) -> Result<(), Failure> {
        let answer = || {
            let mut statement = self.connection.prepare_cached(sql)?;
            let mut rows = statement.query(values)?;
            while let Some(row) = rows.next()? {
                self.counts.borrow_mut().rows += 1;
                if !visit(row) {
                    break;
                }
            }
            Ok(())
        };
        self.ended(sql, answer())
    }

    /// Whether SQLite has not ended the transaction by itself, as it does when the disk is full.
    pub(crate) fn is_in_transaction(&self) -> bool {
        !self.connection.is_autocommit()
    }

    /// For a text that is made for this one time.
    pub(crate) fn run_once(&self, sql: &str) -> Result<(), Failure> {
        let run = || {
            let mut statement = self.connection.prepare(sql)?;
            let mut rows = statement.query([])?;
            while rows.next()?.is_some() {}
            Ok(())
        };
        self.ended(sql, run())
    }

    /// Notes the end of a statement.
    pub(crate) fn ended<T>(&self, sql: &str, result: Result<T, Error>) -> Result<T, Failure> {
        let mut counts = self.counts.borrow_mut();
        match &result {
            Ok(_) => counts.ok += 1,
            Err(error) => {
                counts.failed += 1;
                match error.sqlite_error_code() {
                    Some(ErrorCode::DatabaseBusy) => counts.busy += 1,
                    Some(ErrorCode::DatabaseLocked) => counts.locked += 1,
                    _ => {}
                }
            }
        }
        result.map_err(|error| self.file.failed(sql, &error))
    }
}

impl Drop for Work<'_> {
    fn drop(&mut self) {
        count_sql(self.counts.get_mut());
    }
}
