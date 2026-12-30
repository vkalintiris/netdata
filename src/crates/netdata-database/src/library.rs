// SPDX-License-Identifier: GPL-3.0-or-later
//! What counts for all files: SQLite itself, and how much memory it gets.
use crate::told;
use rusqlite::ffi;

/// More than this SQLite does not get. A statement that needs more fails.
const MOST_BYTES: i64 = 256 << 20;

/// From here on SQLite takes pages out of its caches first.
const ENOUGH_BYTES: i64 = 32 << 20;

/// Comes before a file is opened. The log has why it fails.
pub(crate) fn start() -> bool {
    // One that takes no care of threads at all would damage memory. With 2, the other mode that does, nobody has tried the Agent.
    // SAFETY: it only gives a number.
    if unsafe { ffi::sqlite3_threadsafe() } != 1 {
        told::error("SQLITE: the system library is not built with SQLITE_THREADSAFE=1");
        return false;
    }
    // SAFETY: any thread may call it at any time.
    if unsafe { ffi::sqlite3_initialize() } != ffi::SQLITE_OK {
        return false;
    }
    // SAFETY: any thread may set the limits at any time, and -1 only asks for them.
    let [hard, soft] = unsafe {
        ffi::sqlite3_hard_heap_limit64(MOST_BYTES);
        ffi::sqlite3_soft_heap_limit64(ENOUGH_BYTES);
        [
            ffi::sqlite3_hard_heap_limit64(-1),
            ffi::sqlite3_soft_heap_limit64(-1),
        ]
    };
    let [hard, soft] = [hard >> 20, soft >> 20];
    told::info(&format!(
        "SQLITE: heap memory hard limit {hard}MiB, soft limit {soft}MiB"
    ));
    true
}

/// How many bytes SQLite has now, for all files.
pub(crate) fn memory() -> i64 {
    // SAFETY: any thread may ask at any time.
    unsafe { ffi::sqlite3_memory_used() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn sqlite_starts_with_limits_and_says_what_it_uses() {
        assert!(start());
        // SAFETY: -1 only asks.
        let limits = unsafe {
            [
                ffi::sqlite3_hard_heap_limit64(-1),
                ffi::sqlite3_soft_heap_limit64(-1),
            ]
        };
        assert_eq!(limits, [256 << 20, 32 << 20]);
        let _open = Connection::open_in_memory().unwrap();
        assert!(memory() > 0);
    }
}
