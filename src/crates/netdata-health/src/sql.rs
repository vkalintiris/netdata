// SPDX-License-Identifier: GPL-3.0-or-later
//! SQL on the database of the Agent, through its SQLite.

use std::cell;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::null_mut;

use crate::interface::{self as c, Bytes, Cell, CellKind};

/// A statement that runs for each event: the health thread prepares it once.
#[derive(Clone, Copy)]
pub(crate) enum Often {
    Update = 1,
    Insert,
    InsertDetail,
    SetLatest,
    LastSent,
    Queue,
    Due,
    Known,
    HasNoCondition,
    MoveKnown,
    Submit,
    TakeOffQueue,
    NextDue,
}

const _: () = assert!((Often::NextDue as usize) < c::MOST_KEPT_STATEMENTS);

pub(crate) struct Statement {
    text: &'static str,
    slot: usize,
}

impl Statement {
    pub(crate) const fn new(text: &'static str) -> Self {
        Self { text, slot: 0 }
    }

    pub(crate) const fn often(text: &'static str, which: Often) -> Self {
        let slot = which as usize;
        Self { text, slot }
    }

    /// Runs it, and gives each row of the answer to the visitor. While a row is visited, the statement is not over: what it
    /// changed, and what the visitor changes, is one transaction. `false` if it did not work, which is in the Agent's log then.
    pub(crate) fn run(&self, values: &[Value<'_>], mut visit: impl FnMut(&Row<'_>)) -> bool {
        self.run_while(values, |row| {
            visit(row);
            true
        })
    }

    /// The same, until the visitor says `false`.
    pub(crate) fn run_while(
        &self,
        values: &[Value<'_>],
        mut visit: impl FnMut(&Row<'_>) -> bool,
    ) -> bool {
        self.run_at(null_mut(), values, &mut visit)
    }

    fn run_at(
        &self,
        place: *mut *mut c_void,
        values: &[Value<'_>],
        mut visit: &mut dyn FnMut(&Row<'_>) -> bool,
    ) -> bool {
        let context = (&raw mut visit).cast();
        let (text, count) = (Bytes::of(self.text.as_bytes()), values.len());
        let values = values.as_ptr().cast();
        // SAFETY: the text and the values are valid for the call, the visitor gets what it expects, and the place is null or
        // that of `Prepared`.
        unsafe { c::nd_health_sql(text, self.slot, place, values, count, visit_row, context) }
    }

    /// For a statement that has no answer.
    pub(crate) fn run_only(&self, values: &[Value<'_>]) -> bool {
        self.run(values, |_| {})
    }
}

/// A statement that runs for each of several events in a row, and is prepared for the first one.
pub(crate) struct Prepared {
    statement: &'static Statement,
    place: cell::Cell<*mut c_void>,
}

impl Prepared {
    pub(crate) fn new(statement: &'static Statement) -> Self {
        // the health thread would keep it already
        assert!(statement.slot == 0);
        let place = cell::Cell::new(null_mut());
        Self { statement, place }
    }

    /// As `Statement::run`.
    pub(crate) fn run(&self, values: &[Value<'_>], mut visit: impl FnMut(&Row<'_>)) -> bool {
        let place = self.place.as_ptr();
        self.statement.run_at(place, values, &mut |row| {
            visit(row);
            true
        })
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        // SAFETY: it comes from `nd_health_sql`, on this thread, and nobody has it after this.
        unsafe { c::nd_health_end_sql(self.place.get()) };
    }
}

/// Calls the visitor that `context` points to.
unsafe extern "C" fn visit_row(context: *mut c_void, cells: *const Cell, count: usize) -> bool {
    // SAFETY: the caller of the statement gave the visitor and does not use it meanwhile; the cells are valid for this call.
    unsafe {
        let visit = &mut *context.cast::<&mut dyn FnMut(&Row<'_>) -> bool>();
        visit(&Row(std::slice::from_raw_parts(cells, count)))
    }
}

/// A value of a statement.
#[repr(transparent)]
pub(crate) struct Value<'a>(Cell, PhantomData<&'a [u8]>);

impl<'a> Value<'a> {
    fn new(kind: CellKind, number: i64, real: f64, text: &'a [u8]) -> Self {
        let text = Bytes::of(text);
        let cell = Cell {
            kind,
            number,
            real,
            text,
        };
        Self(cell, PhantomData)
    }

    pub(crate) fn number(number: impl Into<i64>) -> Self {
        Self::new(CellKind::Number, number.into(), 0.0, &[])
    }

    pub(crate) fn real(real: f64) -> Self {
        Self::new(CellKind::Real, 0, real, &[])
    }

    /// NULL if it is empty.
    pub(crate) fn text(text: &'a [u8]) -> Self {
        let kind = if text.is_empty() {
            CellKind::Null
        } else {
            CellKind::Text
        };
        Self::new(kind, 0, 0.0, text)
    }

    pub(crate) fn uuid(uuid: &'a [u8; 16]) -> Self {
        Self::new(CellKind::Bytes, 0, 0.0, uuid)
    }
}

/// A row of an answer. As in SQLite, a number that is missing is 0.
pub(crate) struct Row<'a>(&'a [Cell]);

impl Row<'_> {
    pub(crate) fn is_null(&self, column: usize) -> bool {
        matches!(self.0[column].kind, CellKind::Null)
    }

    pub(crate) fn number(&self, column: usize) -> i64 {
        let cell = &self.0[column];
        match cell.kind {
            CellKind::Real => cell.real as i64,
            _ => cell.number,
        }
    }

    pub(crate) fn real(&self, column: usize) -> f64 {
        let cell = &self.0[column];
        match cell.kind {
            CellKind::Number => cell.number as f64,
            _ => cell.real,
        }
    }

    /// Bytes are a text too, as SQLite gives them to C.
    pub(crate) fn text(&self, column: usize) -> &[u8] {
        let cell = &self.0[column];
        if !matches!(cell.kind, CellKind::Text | CellKind::Bytes) {
            return &[];
        }
        // SAFETY: the text is valid as long as the row.
        let text = unsafe { cell.text.get() };
        // for C, a text ends there
        text.split(|byte| *byte == 0).next().unwrap_or_default()
    }

    /// `None` if there is something else.
    pub(crate) fn uuid(&self, column: usize) -> Option<[u8; 16]> {
        let cell = &self.0[column];
        if !matches!(cell.kind, CellKind::Bytes) {
            return None;
        }
        // SAFETY: the bytes are valid as long as the row.
        unsafe { cell.text.get() }.try_into().ok()
    }
}
