// SPDX-License-Identifier: GPL-3.0-or-later
//! SQL on `alerts.db`, through the SQLite of the Agent. `store.rs` writes it, and `log.rs` reads it for the API. And on the
//! database of the Agent, for `cloud.rs`.
use crate::interface::{self as c, DbResult};
pub(crate) use c::DbMode as Mode;
use netdata_health::Bytes;
use std::ffi::c_void;

/// A connection, for one thread at a time.
pub(crate) struct Db(*mut c_void);

// SAFETY: C does not care which thread uses it, and one at a time does.
unsafe impl Send for Db {}

#[derive(Clone, Debug)]
pub(crate) enum Value {
    Text(String),
    Number(i64),
    Bytes(Vec<u8>),
    /// NaN is NULL.
    Real(f64),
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

    /// Runs a statement for each of the rows, or once without any. `visit` gets each row of the answer, which has `N` columns,
    /// until it says `false`.
    fn go<const N: usize, V: FnMut([Value; N]) -> bool>(
        &self,
        sql: &str,
        rows: &[Vec<Value>],
        mut visit: V,
    ) -> Result<(), DbResult> {
        const { assert!(N <= c::MOST_COLUMNS) }
        extern "C" fn row<const N: usize, V: FnMut([Value; N]) -> bool>(
            context: *mut c_void,
            row: *const c::Cell,
        ) -> bool {
            // SAFETY: the context is `visit` below, which nothing else uses during the call.
            let visit = unsafe { &mut *context.cast::<V>() };
            // SAFETY: a row always has `MOST_COLUMNS` cells.
            let cells = unsafe { &*row.cast::<[c::Cell; N]>() };
            visit(cells.map(|cell| match cell.kind {
                // SAFETY: the texts are valid for the call.
                c::CellKind::Text => Value::Text(unsafe { c::string(cell.text) }),
                // SAFETY: as above.
                c::CellKind::Bytes => Value::Bytes(unsafe { cell.text.get() }.to_vec()),
                c::CellKind::Number => Value::Number(cell.number),
                c::CellKind::Real => Value::Real(cell.real),
            }))
        }
        let cell = |value: &Value| {
            let (kind, text, number, real) = match value {
                Value::Text(text) => (c::CellKind::Text, text.as_bytes(), 0, 0.0),
                Value::Bytes(bytes) => (c::CellKind::Bytes, &**bytes, 0, 0.0),
                Value::Number(number) => (c::CellKind::Number, &[][..], *number, 0.0),
                Value::Real(real) => (c::CellKind::Real, &[][..], 0, *real),
            };
            c::Cell {
                kind,
                text: Bytes::of(text),
                number,
                real,
            }
        };
        let cells: Vec<_> = rows.iter().flatten().map(cell).collect();
        let columns = rows.first().map_or(0, Vec::len);
        // SAFETY: the cells and their texts are valid for the call, and the context is what `row` expects.
        done(unsafe {
            c::nd_alerts_db_run(
                self.0,
                Bytes::of(sql.as_bytes()),
                cells.as_ptr(),
                columns,
                rows.len(),
                row::<N, V>,
                (&raw mut visit).cast(),
            )
        })
    }

    pub(crate) fn run(&self, sql: &str, rows: &[Vec<Value>]) -> Result<(), DbResult> {
        self.go(sql, rows, |_: [Value; 0]| true)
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
        mut visit: impl FnMut([Value; N]),
    ) -> Result<(), DbResult> {
        self.each_while(sql, values, |row| {
            visit(row);
            true
        })
    }

    /// The same, until the visitor says `false`.
    pub(crate) fn each_while<const N: usize>(
        &self,
        sql: &str,
        values: Vec<Value>,
        visit: impl FnMut([Value; N]) -> bool,
    ) -> Result<(), DbResult> {
        self.go(sql, &[values], visit)
    }

    /// All rows of the answer.
    pub(crate) fn read<const N: usize>(&self, sql: &str) -> Result<Vec<[Value; N]>, DbResult> {
        let mut rows = Vec::new();
        self.go(sql, &[], |row| {
            rows.push(row);
            true
        })?;
        Ok(rows)
    }
}
