// SPDX-License-Identifier: GPL-3.0-or-later
//! SQL through the SQLite of the Agent: on its database, or on that of the alerts of `alerts.d`.

use std::cell;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::null_mut;
#[cfg(feature = "agent-tests")]
use std::sync::{Arc, Mutex};

#[cfg(feature = "agent-tests")]
use crate::entry::lock;
use crate::interface::{self as c, Bytes, Cell, CellKind, SqlEnd};

/// Called with each statement, before it runs.
#[cfg(feature = "agent-tests")]
pub(crate) type Hook = Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(feature = "agent-tests")]
pub(crate) static BEFORE_EACH: Mutex<Option<Hook>> = Mutex::new(None);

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

#[derive(Clone, Copy)]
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
        self.run_at(null_mut(), null_mut(), values, &mut visit, None) == SqlEnd::Done
    }

    /// As `run`, until `is_over`, which is also asked while there is no row to give.
    pub(crate) fn run_until(
        &self,
        values: &[Value<'_>],
        is_over: &dyn Fn() -> bool,
        mut visit: impl FnMut(&Row<'_>),
    ) -> bool {
        let mut visit = |row: &Row<'_>| {
            visit(row);
            true
        };
        self.run_at(null_mut(), null_mut(), values, &mut visit, Some(is_over)) == SqlEnd::Done
    }

    fn run_at(
        &self,
        connection: *mut c_void,
        place: *mut *mut c_void,
        values: &[Value<'_>],
        visit: &mut dyn FnMut(&Row<'_>) -> bool,
        is_over: Option<&dyn Fn() -> bool>,
    ) -> SqlEnd {
        #[cfg(feature = "agent-tests")]
        {
            let hook = lock(&BEFORE_EACH).clone();
            hook.inspect(|hook| hook(self.text));
        }

        let ask = is_over.map(|_| is_nobody_waiting as c::IsOver);
        let mut asked = Asked {
            visit,
            is_over: is_over.unwrap_or(&|| false),
        };
        let context = (&raw mut asked).cast();
        let (text, count) = (Bytes::of(self.text.as_bytes()), values.len());
        let values = values.as_ptr().cast();
        // SAFETY: the text and the values are valid for the call, both functions get what they expect, and the connection and the
        // place are null or those of `Prepared`.
        unsafe {
            c::nd_health_sql(
                connection, text, self.slot, place, values, count, visit_row, ask, context,
            )
        }
    }

    /// For a statement that has no answer.
    pub(crate) fn run_only(&self, values: &[Value<'_>]) -> bool {
        self.run(values, |_| {})
    }
}

/// A statement that runs several times in a row, and is prepared for the first one.
pub struct Prepared<'a> {
    statement: Statement,
    /// Null for the database of the Agent.
    connection: *mut c_void,
    place: cell::Cell<*mut c_void>,
    of_connection: PhantomData<&'a c_void>,
}

impl Prepared<'_> {
    pub(crate) fn new(statement: &Statement) -> Self {
        // the health thread would keep it already
        assert!(statement.slot == 0);
        Self::at(null_mut(), *statement)
    }

    fn at(connection: *mut c_void, statement: Statement) -> Self {
        Self {
            statement,
            connection,
            place: cell::Cell::new(null_mut()),
            of_connection: PhantomData,
        }
    }

    /// # Safety
    /// `connection` is one of the Agent's SQLite. It stays open for `'a`, and no other thread uses it meanwhile, unless it is that of
    /// the database of the Agent.
    #[must_use]
    pub unsafe fn on(connection: *mut c_void, text: &'static str) -> Self {
        Self::at(connection, Statement::new(text))
    }

    /// As `Statement::run`.
    pub(crate) fn run(&self, values: &[Value<'_>], mut visit: impl FnMut(&Row<'_>)) -> bool {
        let end = self.run_while(values, |row| {
            visit(row);
            true
        });
        end == SqlEnd::Done
    }

    /// Gives the rows of the answer to the visitor until it says `false`.
    pub fn run_while(
        &self,
        values: &[Value<'_>],
        mut visit: impl FnMut(&Row<'_>) -> bool,
    ) -> SqlEnd {
        let (connection, place) = (self.connection, self.place.as_ptr());
        self.statement
            .run_at(connection, place, values, &mut visit, None)
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        // SAFETY: it comes from `nd_health_sql`, on this thread, and nobody has it after this.
        unsafe { c::nd_health_end_sql(self.place.get()) };
    }
}

/// Who runs a statement.
struct Asked<'a> {
    visit: &'a mut dyn FnMut(&Row<'_>) -> bool,
    is_over: &'a dyn Fn() -> bool,
}

/// Asks who runs the statement. `context` points to an `Asked`.
unsafe extern "C" fn is_nobody_waiting(context: *mut c_void) -> bool {
    // SAFETY: the caller of the statement gave it, and only the visitor is used mutably.
    unsafe { ((*context.cast::<Asked<'_>>()).is_over)() }
}

/// Calls the visitor of the `Asked` that `context` points to.
unsafe extern "C" fn visit_row(context: *mut c_void, cells: *const Cell, count: usize) -> bool {
    // SAFETY: the caller of the statement gave the visitor and does not use it meanwhile; the cells are valid for this call.
    unsafe {
        ((*context.cast::<Asked<'_>>()).visit)(&Row(std::slice::from_raw_parts(cells, count)))
    }
}

/// A value of a statement.
#[repr(transparent)]
pub struct Value<'a>(Cell, PhantomData<&'a [u8]>);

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

    pub fn number(number: impl Into<i64>) -> Self {
        Self::new(CellKind::Number, number.into(), 0.0, &[])
    }

    #[must_use]
    pub fn real(real: f64) -> Self {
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

    /// Also an empty text is one.
    #[must_use]
    pub fn empty_or_text(text: &'a [u8]) -> Self {
        Self::new(CellKind::Text, 0, 0.0, text)
    }

    #[must_use]
    pub fn null() -> Self {
        Self::new(CellKind::Null, 0, 0.0, &[])
    }

    #[must_use]
    pub fn uuid(uuid: &'a [u8; 16]) -> Self {
        Self::new(CellKind::Bytes, 0, 0.0, uuid)
    }
}

/// A row of an answer. As in SQLite, a number that is missing is 0.
pub struct Row<'a>(&'a [Cell]);

impl Row<'_> {
    pub(crate) fn is_null(&self, column: usize) -> bool {
        matches!(self.0[column].kind, CellKind::Null)
    }

    #[must_use]
    pub fn number(&self, column: usize) -> i64 {
        let cell = &self.0[column];
        match cell.kind {
            CellKind::Real => cell.real as i64,
            _ => cell.number,
        }
    }

    /// As `number`, but `None` for a text.
    #[must_use]
    pub fn only_number(&self, column: usize) -> Option<i64> {
        let is_text = matches!(self.0[column].kind, CellKind::Text | CellKind::Bytes);
        (!is_text).then(|| self.number(column))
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

    /// All of a text, also what follows a NUL. `None` if there is something else.
    #[must_use]
    pub fn whole_text(&self, column: usize) -> Option<String> {
        let cell = &self.0[column];
        if !matches!(cell.kind, CellKind::Text) {
            return None;
        }
        // SAFETY: the text is valid as long as the row.
        let text = unsafe { cell.text.get() };
        Some(String::from_utf8_lossy(text).into_owned())
    }

    /// `None` if there is something else.
    #[must_use]
    pub fn uuid(&self, column: usize) -> Option<[u8; 16]> {
        let cell = &self.0[column];
        if !matches!(cell.kind, CellKind::Bytes) {
            return None;
        }
        // SAFETY: the bytes are valid as long as the row.
        unsafe { cell.text.get() }.try_into().ok()
    }
}
