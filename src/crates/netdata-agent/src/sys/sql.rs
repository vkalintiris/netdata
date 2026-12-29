// SPDX-License-Identifier: GPL-3.0-or-later
//! SQL: `src/database/sqlite/sqlite-rust.c`, and functions of `src/database/sqlite/sqlite_functions.c` and of SQLite.
//!
//! The caller may hold locks of its own component that no other user of the same connection waits for. A statement that writes
//! to the Agent's database is no part of the transaction of METASYNC, the thread that writes to it for others: it waits until
//! that one has ended, and holds the lock of these transactions until its last row was visited.
use super::*;

/// How a statement ended.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SqlEnd {
    /// It did all, or as much as the caller wanted.
    Done,
    /// It did not work. Later it may, for example when the disk has space again.
    Failed,
    /// The file is not a database, or a damaged one.
    Damaged,
}

given_by_c!(SqlEnd: Done, Failed, Damaged);

/// What a [`Cell`] has.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum CellKind {
    /// Nothing.
    Null,
    /// Only `number`.
    Number,
    /// Only `real`.
    Real,
    /// `text`. When SQLite gives it, `number` and `real` are the number at its start, as SQLite reads it, or 0.
    Text,
    /// The same with bytes.
    Bytes,
}

given_by_c!(CellKind: Null, Number, Real, Text, Bytes);

/// A value of a statement, or a column of its answer.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Cell {
    /// What it has.
    pub kind: MaybeUninit<CellKind>,
    /// A whole number.
    pub number: i64,
    /// Any other number.
    pub real: f64,
    /// A text or bytes.
    pub text: Bytes,
}

/// Takes a row of the answer, whose cells are valid for the call. Returns false when it wants no more. It MAY run other
/// statements, also on the same connection.
pub type RowVisitor =
    unsafe extern "C" fn(context: *mut c_void, cells: *const Cell, count: usize) -> bool;

agent_types! {
    /// A connection to a database.
    sqlite3 = struct sqlite3;
    /// A prepared statement.
    sqlite3_stmt = struct sqlite3_stmt;
}

unsafe extern "C" {
    /// Opens the database file `filename`, which ends with a NUL. A writer makes the file when there is none, and what it has
    /// committed stays when the computer loses its power. A failure is in the Agent's log, and then the connection is null.
    ///
    /// One thread at a time uses the connection. The caller owns it and closes it with `sqlite3_close_v2`.
    pub fn nd_agent_sql_open(
        filename: *const c_char,
        is_reader: bool,
        connection: *mut *mut sqlite3,
    ) -> MaybeUninit<SqlEnd>;

    /// The connection to the Agent's database, which all threads share and nobody closes. So no caller begins a transaction. Null when
    /// there is none, or none any more.
    pub fn nd_agent_sql_of_agent() -> *mut sqlite3;

    /// A new connection to the Agent's database that only reads: it sees what is committed, and who writes does not wait for it. Null when
    /// the database is in memory, or has a journal with which readers and writers wait for each other, and after a failure, which is in
    /// the Agent's log.
    ///
    /// One thread at a time uses the connection. The caller owns it and closes it with `sqlite3_close_v2`.
    pub fn nd_agent_sql_reader_of_agent() -> *mut sqlite3;

    /// Of SQLite. Closes a connection, when its last statement is freed. Takes back what is not committed. Returns 0.
    pub fn sqlite3_close_v2(connection: *mut sqlite3) -> std::ffi::c_int;

    /// Runs a statement, and gives each row of the answer to the visitor. While a row is visited the statement is not over: what it
    /// changed and what the visitor changes is one transaction. A failure is in the Agent's log, but not more than one in a minute for
    /// the Agent's database, and one for all others.
    ///
    /// - `place`: null for a statement that runs once. Else where the prepared one is, or null for the first time: then it is left
    ///   there. The caller frees it with `nd_agent_sql_free` before it closes the connection, on the same thread.
    /// - `values`: one for each parameter, in the order in which the text names them. Any other number is a failure.
    /// - `is_of_thread`: `finalize_self_prepared_sql_statements` frees the one that is left at `place`, and not the caller.
    /// - `poll`: null, or asked from time to time, also while there is no row to give. When it says that the work must end the
    ///   statement ends, which is no failure. It works on the connections to the Agent's database only.
    ///
    /// May wait for the disk and for other users of the database.
    pub fn nd_agent_sql_run(
        connection: *mut sqlite3,
        statement: Bytes,
        place: *mut *mut sqlite3_stmt,
        is_of_thread: bool,
        values: *const Cell,
        count: usize,
        visit: RowVisitor,
        context: *mut c_void,
        poll: *const Poll<'_>,
    ) -> MaybeUninit<SqlEnd>;

    /// Frees a statement that `nd_agent_sql_run` left at a place. It may be null.
    pub fn nd_agent_sql_free(statement: *mut sqlite3_stmt);

    /// Frees the statements of the calling thread. Takes the lock of the list of threads inside.
    pub fn finalize_self_prepared_sql_statements();
}
