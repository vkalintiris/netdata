// SPDX-License-Identifier: GPL-3.0-or-later
//! The one way to run statements.
use crate::{
    connection::File,
    failure::Failure,
    told::{SqlCounts, count_sql},
};
use rusqlite::{Connection, Error, ErrorCode, Params, Row, ffi};
use std::{
    cell::{Cell, RefCell},
    ffi::{c_int, c_void},
    ptr,
};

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
        visit: impl FnMut(&Row<'_>) -> bool,
    ) -> Result<(), Failure> {
        let result = self.try_each(sql, values, visit);
        result.map_err(|error| Failure::from(&error))
    }

    /// As [`Work::each`], for who has to say more than that it failed.
    pub(crate) fn try_each(
        &self,
        sql: &'static str,
        values: impl Params,
        mut visit: impl FnMut(&Row<'_>) -> bool,
    ) -> Result<(), Error> {
        #[cfg(any(test, feature = "agent-tests"))]
        crate::meta::probe::runs(sql);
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
        self.noted(sql, answer())
    }

    /// Runs `work`, and ends its statement when `is_over`, which is asked from time to time, also while no row comes. That is no
    /// failure.
    pub(crate) fn until(
        &self,
        is_over: &dyn Fn() -> bool,
        work: impl FnOnce() -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        // less than a millisecond
        const STEPS_OF_SQLITE: c_int = 10_000;

        unsafe extern "C" fn ask(data: *mut c_void) -> c_int {
            // SAFETY: `data` is the `question` below, which lives longer than the handler.
            let question = unsafe { &*data.cast::<Question<'_>>() };
            let is_over = question.has_ended.get() || (question.is_over)();
            question.has_ended.set(is_over);
            is_over.into()
        }

        struct Question<'a> {
            is_over: &'a dyn Fn() -> bool,
            has_ended: Cell<bool>,
        }

        /// Without the handler, also when `work` panics.
        struct Asked<'a>(&'a Connection);

        impl Drop for Asked<'_> {
            fn drop(&mut self) {
                // SAFETY: the connection is open.
                unsafe { ffi::sqlite3_progress_handler(self.0.handle(), 0, None, ptr::null_mut()) };
            }
        }

        let has_ended = Cell::new(false);
        let question = Question { is_over, has_ended };
        let data = ptr::from_ref(&question).cast_mut().cast();
        // SAFETY: the connection is open, only this thread has it, and `Asked` takes the handler away before `question` ends.
        unsafe {
            ffi::sqlite3_progress_handler(
                self.connection.handle(),
                STEPS_OF_SQLITE,
                Some(ask),
                data,
            )
        };
        let asked = Asked(self.connection);
        let result = work();
        drop(asked);
        if question.has_ended.get() {
            return Ok(());
        }
        result
    }

    /// For a text that is made for this one time.
    pub(crate) fn run_once(&self, sql: &str) -> Result<(), Failure> {
        self.try_once(sql).map_err(|error| Failure::from(&error))
    }

    /// As [`Work::run_once`], for who has to say more than that it failed.
    pub(crate) fn try_once(&self, sql: &str) -> Result<(), Error> {
        let run = || {
            let mut statement = self.connection.prepare(sql)?;
            let mut rows = statement.query([])?;
            while rows.next()?.is_some() {}
            Ok(())
        };
        self.noted(sql, run())
    }

    /// Notes the end of a statement.
    pub(crate) fn ended<T>(&self, sql: &str, result: Result<T, Error>) -> Result<T, Failure> {
        let result = self.noted(sql, result);
        result.map_err(|error| Failure::from(&error))
    }

    fn noted<T>(&self, sql: &str, result: Result<T, Error>) -> Result<T, Error> {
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
        result.inspect_err(|error| {
            self.file.failed(sql, error);
        })
    }
}

impl Drop for Work<'_> {
    fn drop(&mut self) {
        count_sql(self.counts.get_mut());
    }
}
