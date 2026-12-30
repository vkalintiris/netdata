// SPDX-License-Identifier: GPL-3.0-or-later

use rusqlite::ffi;

use crate::sys;

const HARD_HEAP_LIMIT: i64 = 256 * 1024 * 1024;
const SOFT_HEAP_LIMIT: i64 = 32 * 1024 * 1024;

/// Sets up the SQLite library of the process (`sqlite_library_init()`): the heap limits. Call once, before the
/// databases are opened.
pub fn init_library() -> rusqlite::Result<()> {
    let (rc, hard, soft) = sys::initialize(HARD_HEAP_LIMIT, SOFT_HEAP_LIMIT);
    if rc != ffi::SQLITE_OK {
        return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(rc), None));
    }
    tracing::info!("SQLITE: heap memory hard limit {hard} bytes, soft limit {soft} bytes");
    Ok(())
}
