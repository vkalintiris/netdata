// SPDX-License-Identifier: GPL-3.0-or-later
//! SQL on `alerts.db`, through the SQLite of the Agent. `store.rs` writes it, and `log.rs` reads it for the API.
use crate::interface::{self as c, DbResult};
pub(crate) use c::DbMode as Mode;
use std::ffi::c_void;

/// A connection, for one thread at a time.
pub(crate) struct Db(*mut c_void);

// SAFETY: C does not care which thread uses it, and one at a time does.
unsafe impl Send for Db {}

#[derive(Clone, Debug)]
pub(crate) enum Value {
    Text(String),
    Number(i64),
}

pub(crate) type Rows = Vec<Vec<Value>>;

fn done(result: DbResult) -> Result<(), DbResult> {
    match result {
        DbResult::Done => Ok(()),
        result => Err(result),
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: it is open, and not used again.
        unsafe { c::nd_alerts_db_close(self.0) };
    }
}

impl Db {
    pub(crate) fn open(mode: Mode) -> Result<Self, DbResult> {
        let mut db = std::ptr::null_mut();
        // SAFETY: the place for the answer is valid.
        done(unsafe { c::nd_alerts_db_open(mode, &mut db) })?;
        Ok(Self(db))
    }

    /// Runs a statement for each of the rows, or once without any. `visit` gets each row of the answer, which has `N` columns.
    fn go<const N: usize, V: FnMut([Value; N])>(
        &self,
        sql: &str,
        rows: &[Vec<Value>],
        mut visit: V,
    ) -> Result<(), DbResult> {
        extern "C" fn row<const N: usize, V: FnMut([Value; N])>(
            context: *mut c_void,
            row: *const c::Cell,
        ) {
            // SAFETY: the context is `visit` below, which nothing else uses during the call.
            let visit = unsafe { &mut *context.cast::<V>() };
            // SAFETY: a row has at least as many cells as the query has columns.
            let cells = unsafe { &*row.cast::<[c::Cell; N]>() };
            visit(cells.map(|cell| match cell.is_text {
                // SAFETY: the texts are valid for the call.
                true => Value::Text(unsafe { cell.text.text() }),
                false => Value::Number(cell.number),
            }));
        }
        let cell = |value: &Value| match value {
            Value::Text(text) => c::Cell {
                is_text: true,
                text: c::Bytes::of(text),
                number: 0,
            },
            Value::Number(number) => c::Cell {
                is_text: false,
                text: c::Bytes::of(""),
                number: *number,
            },
        };
        let cells: Vec<_> = rows.iter().flatten().map(cell).collect();
        let columns = rows.first().map_or(0, Vec::len);
        // SAFETY: the cells and their texts are valid for the call, and the context is what `row` expects.
        done(unsafe {
            c::nd_alerts_db_run(
                self.0,
                c::Bytes::of(sql),
                cells.as_ptr(),
                columns,
                rows.len(),
                row::<N, V>,
                (&raw mut visit).cast(),
            )
        })
    }

    pub(crate) fn run(&self, sql: &str, rows: &[Vec<Value>]) -> Result<(), DbResult> {
        self.go(sql, rows, |_: [Value; 0]| {})
    }

    /// One statement for all rows. Without a row there is nothing to do.
    pub(crate) fn run_each(&self, sql: &str, rows: Rows) -> Result<(), DbResult> {
        match rows.is_empty() {
            true => Ok(()),
            false => self.run(sql, &rows),
        }
    }

    /// Each row of the answer, one at a time.
    pub(crate) fn each<const N: usize>(
        &self,
        sql: &str,
        values: Vec<Value>,
        visit: impl FnMut([Value; N]),
    ) -> Result<(), DbResult> {
        self.go(sql, &[values], visit)
    }

    /// All rows of the answer.
    pub(crate) fn read<const N: usize>(&self, sql: &str) -> Result<Vec<[Value; N]>, DbResult> {
        let mut rows = Vec::new();
        self.go(sql, &[], |row| rows.push(row))?;
        Ok(rows)
    }
}
