// SPDX-License-Identifier: GPL-3.0-or-later

use rusqlite::ffi;

const HARD_HEAP_LIMIT: i64 = 256 * 1024 * 1024;
const SOFT_HEAP_LIMIT: i64 = 32 * 1024 * 1024;

/// Sets up the SQLite library of the process (`sqlite_library_init()`): the heap limits. Call once, before the
/// databases are opened.
pub fn init_library() -> rusqlite::Result<()> {
    // SAFETY: these calls have no preconditions; SQLite is built thread safe and initializes itself.
    let (rc, hard, soft) = unsafe {
        let rc = ffi::sqlite3_initialize();
        ffi::sqlite3_hard_heap_limit64(HARD_HEAP_LIMIT);
        ffi::sqlite3_soft_heap_limit64(SOFT_HEAP_LIMIT);
        (
            rc,
            ffi::sqlite3_hard_heap_limit64(-1),
            ffi::sqlite3_soft_heap_limit64(-1),
        )
    };
    if rc != ffi::SQLITE_OK {
        return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(rc), None));
    }
    tracing::info!("SQLITE: heap memory hard limit {hard} bytes, soft limit {soft} bytes");
    Ok(())
}
