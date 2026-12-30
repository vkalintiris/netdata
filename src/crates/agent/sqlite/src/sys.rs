// SPDX-License-Identifier: GPL-3.0-or-later
//! The calls of SQLite that rusqlite does not wrap, and that of the recovery in `vendor/recover.c`: the `unsafe` code of
//! the crate.

use std::ffi::{CStr, c_char, c_int};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};

use rusqlite::{Connection, ffi};

use crate::conn::Conn;
use crate::stats::CacheStat;

/// The handle of a connection that SQLite serializes itself.
struct Handle(*mut ffi::sqlite3);

// SAFETY: one is made only for a connection with a mutex of its own, so SQLite serializes the calls on it.
unsafe impl Send for Handle {}

/// The writing connection of a database. Its page cache statistics can be read while another thread holds it, which the
/// mutex around the connection does not allow: this keeps the handle beside it.
///
/// The connection does not leave this type: whoever holds it gets `&Conn`, and [`Held::close`] ends it.
pub(crate) struct Writer {
    conn: Mutex<Option<Conn>>,
    /// Emptied before the connection is closed.
    handle: Mutex<Option<Handle>>,
}

/// The connection of a [`Writer`], held by one thread.
pub(crate) struct Held<'a> {
    conn: MutexGuard<'a, Option<Conn>>,
    of: &'a Writer,
}

impl Writer {
    /// Without statistics for a connection that was not opened with `SQLITE_OPEN_FULL_MUTEX`.
    pub(crate) fn new(conn: Conn) -> Self {
        // SAFETY: the handle is that of the open connection of `conn`; only pointers are read from it.
        let handle = unsafe {
            let handle = conn.raw().handle();
            (!ffi::sqlite3_db_mutex(handle).is_null()).then_some(Handle(handle))
        };
        Self {
            handle: Mutex::new(handle),
            conn: Mutex::new(Some(conn)),
        }
    }

    pub(crate) fn lock(&self) -> Held<'_> {
        // a panicking holder has its transaction rolled back, so the connection stays good
        let conn = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        Held { conn, of: self }
    }

    /// `None` while another thread holds it.
    pub(crate) fn try_lock(&self) -> Option<Held<'_>> {
        let conn = match self.conn.try_lock() {
            Ok(conn) => conn,
            Err(TryLockError::Poisoned(conn)) => conn.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        Some(Held { conn, of: self })
    }

    /// Does not wait for who holds the connection. `None` once it is closed.
    pub(crate) fn cache_stat(&self, stat: CacheStat) -> Option<i32> {
        let handle = self.handle.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: the connection is open while the handle is there, and it has a mutex of its own.
        unsafe { db_status(handle.as_ref()?.0, stat) }
    }
}

impl Held<'_> {
    /// `None` once it is closed.
    pub(crate) fn conn(&self) -> Option<&Conn> {
        self.conn.as_ref()
    }

    /// Runs `last` on the connection and closes it. Does nothing when it is closed already.
    pub(crate) fn close(mut self, last: impl FnOnce(&Conn)) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        last(conn);
        // first the handle, so that no statistic is read from a closed connection
        *self
            .of
            .handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        *self.conn = None;
    }
}

/// `sqlite3_db_status()` for a page cache statistic.
pub(crate) fn cache_stat(db: &Connection, stat: CacheStat) -> Option<i32> {
    // SAFETY: the connection is open while it is borrowed. A `Connection` stays on one thread at a time; only that of a
    // `Writer` is read from another one, and it has a mutex.
    unsafe { db_status(db.handle(), stat) }
}

/// # Safety
///
/// `db` must be an open connection that no other thread uses, or one with a mutex of its own.
unsafe fn db_status(db: *mut ffi::sqlite3, stat: CacheStat) -> Option<i32> {
    let (mut current, mut highest) = (0, 0);
    // SAFETY: the caller vouches for the handle; the two pointers are to local integers.
    let rc = unsafe { ffi::sqlite3_db_status(db, stat.op(), &mut current, &mut highest, 0) };
    (rc == ffi::SQLITE_OK).then_some(current)
}

/// The `errno` of the last failed call of the system on this connection.
pub(crate) fn system_errno(db: &Connection) -> c_int {
    // SAFETY: the connection is open while it is borrowed.
    unsafe { ffi::sqlite3_system_errno(db.handle()) }
}

/// Bytes that SQLite has allocated and not freed, for all databases of the process.
pub fn memory_used() -> u64 {
    // SAFETY: a counter of the library, which may be read at any time.
    let used = unsafe { ffi::sqlite3_memory_used() };
    u64::try_from(used).unwrap_or(0)
}

/// Initializes the library and sets its heap limits. Returns the result code and the limits that it then has.
pub(crate) fn initialize(hard_heap_limit: i64, soft_heap_limit: i64) -> (c_int, i64, i64) {
    // SAFETY: these calls have no preconditions; SQLite is built thread safe and initializes itself.
    unsafe {
        let rc = ffi::sqlite3_initialize();
        ffi::sqlite3_hard_heap_limit64(hard_heap_limit);
        ffi::sqlite3_soft_heap_limit64(soft_heap_limit);
        (
            rc,
            ffi::sqlite3_hard_heap_limit64(-1),
            ffi::sqlite3_soft_heap_limit64(-1),
        )
    }
}

unsafe extern "C" {
    fn nd_sqlite_recover(
        input: *const c_char,
        output: *const c_char,
        run_rc: *mut c_int,
        finish_rc: *mut c_int,
    ) -> c_int;
}

/// Salvages `input` into `output`, see `vendor/recover.c`. The result codes of the run and of the clean up, or `None`
/// when it did not start.
pub(crate) fn recover(input: &CStr, output: &CStr) -> Option<(c_int, c_int)> {
    let (mut run_rc, mut finish_rc) = (0, 0);
    // SAFETY: two NUL terminated strings and two integers that live through the call; the function keeps none
    // of the pointers.
    let started =
        unsafe { nd_sqlite_recover(input.as_ptr(), output.as_ptr(), &mut run_rc, &mut finish_rc) };
    (started != 0).then_some((run_rc, finish_rc))
}
