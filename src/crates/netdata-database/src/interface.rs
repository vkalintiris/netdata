// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Agent's C code calls of the databases in Rust. `build.rs` makes `netdata-database.h` from this file, with all of its
//! comments.
//!
//! The rules for both sides:
//! - A function that is named `netdata_database_*` is written in Rust and called by C. The other way round goes through the crate
//!   `netdata-agent`.
//! - Every pointer is valid for the call that receives it and never null, unless its comment says more. The pointer of `Bytes` may be
//!   null when the length is 0.
//! - A panic never reaches C: it stops the Agent.
use crate::settings;
use netdata_agent::Bytes;

/// How SQLite works with the files: the values of the `PRAGMA` with these names.
#[repr(C)]
pub struct Settings {
    /// `INCREMENTAL`, if the user says nothing.
    pub auto_vacuum: Bytes,
    /// `NORMAL`, if the user says nothing.
    pub synchronous: Bytes,
    /// `WAL`, if the user says nothing.
    pub journal_mode: Bytes,
    /// `MEMORY`, if the user says nothing.
    pub temp_store: Bytes,
    /// In bytes.
    pub journal_size_limit: i64,
    /// In pages, or below 0 in KiB.
    pub cache_size: i64,
}

/// Comes before all others. Only the first call counts.
///
/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_set(settings: *const Settings) {
    // SAFETY: the caller follows the rules above.
    let settings = unsafe { &*settings };
    let text = |text: Bytes| {
        // SAFETY: as above.
        String::from_utf8_lossy(unsafe { text.get() }).into_owned()
    };
    settings::set(settings::Settings {
        auto_vacuum: text(settings.auto_vacuum),
        synchronous: text(settings.synchronous),
        journal_mode: text(settings.journal_mode),
        temp_store: text(settings.temp_store),
        journal_size_limit: settings.journal_size_limit,
        cache_size: settings.cache_size,
    });
}
