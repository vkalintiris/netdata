// SPDX-License-Identifier: GPL-3.0-or-later
//! SQL through the SQLite of the Agent: on the Agent's database, or on another file.
//!
//! ```no_run
//! use netdata_agent::sql::{Statement, Value};
//!
//! /// How many charts a host has in the database.
//! fn count_charts(host: &[u8; 16]) -> Option<i64> {
//!     const COUNT: Statement = Statement::new("SELECT COUNT(*) FROM chart WHERE host_id = @host");
//!     let mut count = None;
//!     // What went wrong is in the Agent's log.
//!     COUNT.run(&[Value::uuid(host)], |row| count = Some(row.number(0))).ok()?;
//!     count
//! }
//! ```
//!
//! A statement that writes to the Agent's database is stored for good when it is over, also when METASYNC, the thread that writes
//! there for others, has to take back what it did.
use crate::sys::{Bytes, Poll, sql as sys};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::{CStr, c_void},
    marker::PhantomData,
    mem::MaybeUninit,
    ptr::{self, NonNull},
    rc::Rc,
};

/// Why a statement did not work. The Agent's log has more.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SqlError {
    /// Later it may work, for example when the disk has space again.
    Failed,
    /// The file is not a database, or a damaged one.
    Damaged,
}

/// Any number that C does not list is a failure.
fn result_of(end: Option<sys::SqlEnd>) -> Result<(), SqlError> {
    match end {
        Some(sys::SqlEnd::Done) => Ok(()),
        Some(sys::SqlEnd::Damaged) => Err(SqlError::Damaged),
        Some(sys::SqlEnd::Failed) | None => Err(SqlError::Failed),
    }
}

/// A connection to a database, for one thread at a time.
///
/// Invariant: it owns an open connection.
pub struct Connection(NonNull<sys::sqlite3>);

// SAFETY: SQLite does not care which thread uses it, and one at a time does, since the type is not `Sync`.
unsafe impl Send for Connection {}

impl Connection {
    /// Opens a file only to read, while another connection may write.
    pub fn read(filename: &CStr) -> Result<Self, SqlError> {
        Self::open(filename, true)
    }

    /// Opens a file to write, and makes it when there is none. What is committed stays also when the computer loses its power.
    pub fn write(filename: &CStr) -> Result<Self, SqlError> {
        Self::open(filename, false)
    }

    fn open(filename: &CStr, is_reader: bool) -> Result<Self, SqlError> {
        let mut raw = ptr::null_mut();
        // SAFETY: the name is valid for the call, and `raw` is a place to write to. C has written the result.
        let end = unsafe {
            sys::SqlEnd::known(sys::nd_agent_sql_open(
                filename.as_ptr(),
                is_reader,
                &mut raw,
            ))
        };
        result_of(end)?;
        NonNull::new(raw).map(Self).ok_or(SqlError::Failed)
    }

    /// A statement of this connection, which is prepared when it runs for the first time.
    pub fn prepare(&self, text: &'static str) -> Prepared<'_> {
        Prepared::on(Target::Own(self), text)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: this value owns the connection, and its statements are freed, since they borrow it.
        unsafe { sys::sqlite3_close_v2(self.0.as_ptr()) };
    }
}

/// Which database a statement is for.
#[derive(Clone, Copy)]
enum Target<'a> {
    /// That of the Agent.
    Agent,
    Own(&'a Connection),
}

impl Target<'_> {
    /// `None` when the Agent has closed its database, or has none.
    fn raw(self) -> Option<NonNull<sys::sqlite3>> {
        match self {
            // SAFETY: it has no conditions.
            Target::Agent => NonNull::new(unsafe { sys::nd_agent_sql_of_agent() }),
            Target::Own(connection) => Some(connection.0),
        }
    }
}

/// A statement for the database of the Agent. All threads share the connection, so it MUST NOT begin a transaction.
#[derive(Clone, Copy, Debug)]
pub struct Statement {
    text: &'static str,
    is_often: bool,
}

impl Statement {
    /// One that is prepared each time that it runs.
    pub const fn new(text: &'static str) -> Self {
        let is_often = false;
        Self { text, is_often }
    }

    /// One that a thread with [`KeptStatements`] prepares once.
    pub const fn often(text: &'static str) -> Self {
        let is_often = true;
        Self { text, is_often }
    }

    /// Runs it, and gives each row of the answer to the visitor. While a row is visited, the statement is not over: what it
    /// changed, and what the visitor changes, is one transaction.
    pub fn run(
        &self,
        values: &[Value<'_>],
        mut visit: impl FnMut(&Row<'_>),
    ) -> Result<(), SqlError> {
        self.run_while(values, |row| {
            visit(row);
            true
        })
    }

    /// The same, until the visitor says `false`.
    pub fn run_while(
        &self,
        values: &[Value<'_>],
        mut visit: impl FnMut(&Row<'_>) -> bool,
    ) -> Result<(), SqlError> {
        let kept = self.is_often.then(|| KeptStatements::place(self.text));
        let kept = kept.flatten();
        let place = kept.as_deref().map(|place| (place, Owner::Thread));
        run(Target::Agent, self.text, place, values, &mut visit, None)
    }

    /// For a statement that has no answer.
    pub fn run_only(&self, values: &[Value<'_>]) -> Result<(), SqlError> {
        self.run(values, |_| {})
    }
}

/// A view of the Agent's database for questions that can take long. Who writes there does not wait for them, if the database allows it,
/// and they see only what is committed.
pub struct Reader(Option<Connection>);

impl Reader {
    /// Without a connection of its own, the one that all threads share answers.
    pub fn of_agent() -> Self {
        // SAFETY: it has no conditions, and the caller owns what it gives.
        Self(NonNull::new(unsafe { sys::nd_agent_sql_reader_of_agent() }).map(Connection))
    }

    /// A statement that MUST NOT write.
    pub fn prepare(&self, statement: &Statement) -> Prepared<'_> {
        let target = self.0.as_ref().map_or(Target::Agent, Target::Own);
        Prepared::on(target, statement.text)
    }
}

/// A statement that runs several times in a row, and is prepared for the first one.
///
/// Invariant: it owns the prepared statement at `place`.
pub struct Prepared<'a> {
    target: Target<'a>,
    text: &'static str,
    place: Place,
}

impl Prepared<'static> {
    /// For the database of the Agent.
    pub fn new(statement: &Statement) -> Self {
        Self::on(Target::Agent, statement.text)
    }
}

impl<'a> Prepared<'a> {
    fn on(target: Target<'a>, text: &'static str) -> Self {
        Self {
            target,
            text,
            place: Place::new(),
        }
    }

    /// As [`Statement::run`].
    pub fn run(
        &self,
        values: &[Value<'_>],
        mut visit: impl FnMut(&Row<'_>),
    ) -> Result<(), SqlError> {
        self.run_while(values, |row| {
            visit(row);
            true
        })
    }

    /// The same, until the visitor says `false`.
    pub fn run_while(
        &self,
        values: &[Value<'_>],
        mut visit: impl FnMut(&Row<'_>) -> bool,
    ) -> Result<(), SqlError> {
        let place = Some((&self.place, Owner::Caller));
        run(self.target, self.text, place, values, &mut visit, None)
    }

    /// As [`run`](Self::run), until `is_over`, which is also asked while there is no row to give, if the database is that of the Agent.
    /// It MUST NOT use a database.
    pub fn run_until(
        &self,
        values: &[Value<'_>],
        is_over: &dyn Fn() -> bool,
        mut visit: impl FnMut(&Row<'_>),
    ) -> Result<(), SqlError> {
        let place = Some((&self.place, Owner::Caller));
        let mut visit = |row: &Row<'_>| {
            visit(row);
            true
        };
        run(
            self.target,
            self.text,
            place,
            values,
            &mut visit,
            Some(is_over),
        )
    }

    /// For a statement that has no answer.
    pub fn run_only(&self, values: &[Value<'_>]) -> Result<(), SqlError> {
        self.run(values, |_| {})
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the statement. It is not `Send`, so this is the thread that prepared it.
        unsafe { sys::nd_agent_sql_free(self.place.prepared.get()) }
    }
}

/// Where a prepared statement stays between two runs.
struct Place {
    /// Null before the first run.
    prepared: Cell<*mut sys::sqlite3_stmt>,
    /// It runs now. The visitor of its rows may want it again.
    is_running: Cell<bool>,
}

impl Place {
    fn new() -> Self {
        Self {
            prepared: Cell::new(ptr::null_mut()),
            is_running: Cell::new(false),
        }
    }
}

/// Who frees the prepared statement at a place.
#[derive(Clone, Copy)]
enum Owner {
    Caller,
    /// With the others of the thread.
    Thread,
}

/// The statements of [`Statement::often`] that a thread has prepared.
type OfThread = HashMap<&'static str, Rc<Place>>;

thread_local! {
    /// `None` for a thread that keeps none.
    static KEPT: RefCell<Option<OfThread>> = const { RefCell::new(None) };
}

/// As long as a thread has it, it prepares each [`Statement::often`] once. For a thread that runs them for each event. It has room for
/// 32 of them.
///
/// Invariant: it belongs to its thread, whose statements are in `KEPT`.
pub struct KeptStatements(PhantomData<*mut ()>);

impl KeptStatements {
    /// For the calling thread, which has none yet.
    #[expect(clippy::new_without_default, reason = "it is not a value")]
    pub fn new() -> Self {
        let before = KEPT.replace(Some(HashMap::new()));
        assert!(before.is_none(), "this thread keeps its statements already");
        Self(PhantomData)
    }

    /// Where the calling thread keeps this one. `None` if it keeps none.
    fn place(text: &'static str) -> Option<Rc<Place>> {
        KEPT.with_borrow_mut(|kept| {
            let place = kept.as_mut()?.entry(text);
            Some(place.or_insert_with(|| Rc::new(Place::new())).clone())
        })
    }
}

impl Drop for KeptStatements {
    fn drop(&mut self) {
        let kept = KEPT.take().unwrap_or_default();
        let is_free = |place: &Rc<_>| Rc::strong_count(place) == 1;
        assert!(kept.values().all(is_free), "one of these statements runs");
        // SAFETY: nobody has a statement of this thread any more: `KEPT` had them, and none runs.
        unsafe { sys::finalize_self_prepared_sql_statements() }
    }
}

/// Without a place, the statement is prepared for this run alone.
fn run(
    target: Target<'_>,
    text: &'static str,
    place: Option<(&Place, Owner)>,
    values: &[Value<'_>],
    mut visit: Visitor<'_>,
    is_over: Option<IsOver<'_>>,
) -> Result<(), SqlError> {
    let connection = target.raw().ok_or(SqlError::Failed)?;
    #[cfg(any(test, feature = "agent-tests"))]
    before_each::call(text);

    // The rows of a statement that runs would be lost if it began again.
    let place = place.filter(|(place, _)| !place.is_running.get());
    let (prepared, is_of_thread) = match place {
        Some((place, owner)) => (place.prepared.as_ptr(), matches!(owner, Owner::Thread)),
        None => (ptr::null_mut(), false),
    };
    let poll = is_over.as_ref().map(|is_over| Poll {
        context: ptr::from_ref(is_over).cast_mut().cast(),
        go_on,
        _stop: PhantomData,
    });
    let set_running = |is_running| place.map(|(place, _)| place.is_running.set(is_running));
    set_running(true);
    // SAFETY: the connection is open. The text, the values and the poll are valid for the call, and `Value` is a `Cell`. The place is
    // null, or has null or what an earlier call for this connection and text left. Both functions get what they expect.
    let end = unsafe {
        sys::SqlEnd::known(sys::nd_agent_sql_run(
            connection.as_ptr(),
            Bytes::of(text.as_bytes()),
            prepared,
            is_of_thread,
            values.as_ptr().cast(),
            values.len(),
            visit_row,
            (&raw mut visit).cast(),
            poll.as_ref().map_or(ptr::null(), ptr::from_ref),
        ))
    };
    set_running(false);
    result_of(end)
}

type Visitor<'a> = &'a mut dyn FnMut(&Row<'_>) -> bool;

type IsOver<'a> = &'a dyn Fn() -> bool;

/// Whether somebody still waits for the statement. It runs inside SQLite.
///
/// # Safety
/// `context` points to an `IsOver`.
unsafe extern "C" fn go_on(context: *mut c_void) -> bool {
    // SAFETY: the caller promises it, and `run` keeps it until C is back.
    let is_over = unsafe { *context.cast_const().cast::<IsOver<'_>>() };
    !is_over()
}

/// Gives a row to the visitor.
///
/// # Safety
/// `context` points to a `Visitor` that nobody else uses, and the cells are valid for this call.
unsafe extern "C" fn visit_row(
    context: *mut c_void,
    cells: *const sys::Cell,
    count: usize,
) -> bool {
    // SAFETY: the caller promises it.
    let (visit, cells) = unsafe {
        let visit = &mut *context.cast::<Visitor<'_>>();
        (visit, std::slice::from_raw_parts(cells, count))
    };
    visit(&Row(cells))
}

/// A value of a statement.
#[repr(transparent)]
pub struct Value<'a>(sys::Cell, PhantomData<&'a [u8]>);

impl<'a> Value<'a> {
    fn new(kind: sys::CellKind, number: i64, real: f64, text: &'a [u8]) -> Self {
        let text = Bytes::of(text);
        let cell = sys::Cell {
            kind: MaybeUninit::new(kind),
            number,
            real,
            text,
        };
        Self(cell, PhantomData)
    }

    /// A whole number.
    pub fn number(number: impl Into<i64>) -> Self {
        Self::new(sys::CellKind::Number, number.into(), 0.0, &[])
    }

    /// Any number.
    pub fn real(real: f64) -> Self {
        Self::new(sys::CellKind::Real, 0, real, &[])
    }

    /// A text, but NULL if it is empty.
    pub fn text(text: &'a [u8]) -> Self {
        let kind = if text.is_empty() {
            sys::CellKind::Null
        } else {
            sys::CellKind::Text
        };
        Self::new(kind, 0, 0.0, text)
    }

    /// Also an empty text is one.
    pub fn empty_or_text(text: &'a [u8]) -> Self {
        Self::new(sys::CellKind::Text, 0, 0.0, text)
    }

    /// NULL.
    pub fn null() -> Self {
        Self::new(sys::CellKind::Null, 0, 0.0, &[])
    }

    /// Its 16 bytes.
    pub fn uuid(uuid: &'a [u8; 16]) -> Self {
        Self::new(sys::CellKind::Bytes, 0, 0.0, uuid)
    }
}

/// A row of an answer. As in SQLite, a number that is missing is 0.
pub struct Row<'a>(&'a [sys::Cell]);

impl Row<'_> {
    /// Any number that C does not list is nothing.
    fn kind(&self, column: usize) -> sys::CellKind {
        // SAFETY: C has written the cell.
        unsafe { sys::CellKind::known(self.0[column].kind) }.unwrap_or(sys::CellKind::Null)
    }

    /// Whether there is nothing.
    pub fn is_null(&self, column: usize) -> bool {
        matches!(self.kind(column), sys::CellKind::Null)
    }

    /// A whole number, also the one at the start of a text.
    pub fn number(&self, column: usize) -> i64 {
        let cell = &self.0[column];
        match self.kind(column) {
            sys::CellKind::Real => cell.real as i64,
            _ => cell.number,
        }
    }

    /// As `number`, but `None` for a text.
    pub fn only_number(&self, column: usize) -> Option<i64> {
        let is_text = matches!(
            self.kind(column),
            sys::CellKind::Text | sys::CellKind::Bytes
        );
        (!is_text).then(|| self.number(column))
    }

    /// Any number, also the one at the start of a text.
    pub fn real(&self, column: usize) -> f64 {
        let cell = &self.0[column];
        match self.kind(column) {
            sys::CellKind::Number => cell.number as f64,
            _ => cell.real,
        }
    }

    /// A text up to the first NUL, empty if there is something else. Bytes are a text too, as SQLite gives them to C.
    pub fn text(&self, column: usize) -> &[u8] {
        let cell = &self.0[column];
        if !matches!(
            self.kind(column),
            sys::CellKind::Text | sys::CellKind::Bytes
        ) {
            return &[];
        }
        // SAFETY: the text is valid as long as the row.
        let text = unsafe { cell.text.get() };
        // for C, it ends there
        text.split(|byte| *byte == 0).next().unwrap_or_default()
    }

    /// All of a text, also what follows a NUL. `None` if there is something else.
    pub fn whole_text(&self, column: usize) -> Option<String> {
        let cell = &self.0[column];
        if !matches!(self.kind(column), sys::CellKind::Text) {
            return None;
        }
        // SAFETY: the text is valid as long as the row.
        let text = unsafe { cell.text.get() };
        Some(String::from_utf8_lossy(text).into_owned())
    }

    /// 16 bytes. `None` if there is something else.
    pub fn uuid(&self, column: usize) -> Option<[u8; 16]> {
        let cell = &self.0[column];
        if !matches!(self.kind(column), sys::CellKind::Bytes) {
            return None;
        }
        // SAFETY: the bytes are valid as long as the row.
        unsafe { cell.text.get() }.try_into().ok()
    }
}

/// So that a test can do something at a statement.
#[cfg(any(test, feature = "agent-tests"))]
pub mod before_each {
    use std::sync::{Arc, Mutex, PoisonError};

    /// Gets the text of a statement.
    pub type Hook = Arc<dyn Fn(&str) + Send + Sync>;

    static HOOK: Mutex<Option<Hook>> = Mutex::new(None);

    /// Has this called with each statement, on its thread, before it runs. `None` ends that.
    pub fn set(hook: Option<Hook>) {
        *HOOK.lock().unwrap_or_else(PoisonError::into_inner) = hook;
    }

    pub(super) fn call(text: &str) {
        let hook = HOOK.lock().unwrap_or_else(PoisonError::into_inner).clone();
        hook.inspect(|hook| hook(text));
    }
}
