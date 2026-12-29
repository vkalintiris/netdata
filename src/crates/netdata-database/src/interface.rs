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
use crate::{failure::Failure, models::Models, settings};
use netdata_agent::Bytes;
use std::{path::Path, slice, sync::OnceLock};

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

static MODELS: OnceLock<Models> = OnceLock::new();

/// What machine learning knows of a dimension from some hours of its data.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Model {
    /// The UUID of the dimension.
    pub dimension: [u8; 16],
    /// When its data begins, in seconds.
    pub after: i64,
    /// When its data ends, in seconds.
    pub before: i64,
    /// The smallest distance to a center.
    pub min_dist: f64,
    /// The largest distance to a center.
    pub max_dist: f64,
    /// The two centers.
    pub centers: [[f64; 6]; 2],
}

/// What became of a batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub enum Stored {
    /// It is in the file.
    Yes,
    /// It is not. Something refused it, and the transaction was rolled back.
    RolledBack,
    /// It is not.
    No,
}

/// What became of the question for the models of a dimension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub enum Loaded {
    /// Here they are, maybe none.
    Yes,
    /// Another question may work.
    Failed,
    /// No question will work until the Agent starts again.
    Closed,
}

/// Opens `ml.db` in this directory, after it set a damaged one aside. `now_us` gets into the name of that one. When the file cannot
/// be opened, nothing is stored or loaded. Only the first call counts.
///
/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_open_models(directory: Bytes, now_us: u64) {
    // SAFETY: the caller follows the rules above.
    let directory = path(unsafe { directory.get() });
    MODELS.get_or_init(|| Models::open(directory, now_us));
}

/// Stores a batch, all of it or nothing. A model replaces the one of its dimension with the same `after`, and those of its dimension
/// that end more than `keep_s` before it are deleted. Then up to `prune_most` models of all dimensions are deleted that begin before
/// `prune_before_s`.
///
/// # Safety
/// The arguments must follow the rules of this file, and `models` must have `count` models.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_models(
    models: *const Model,
    count: usize,
    keep_s: i64,
    prune_before_s: i64,
    prune_most: u32,
    now_s: i64,
) -> Stored {
    // SAFETY: as above.
    let models = unsafe { slice::from_raw_parts(models, count) };
    MODELS.get().map_or(Stored::No, |store| {
        store.store(models, keep_s, prune_before_s, prune_most, now_s)
    })
}

/// Gives the newest models of a dimension that begin at `after_s` or later, the oldest of them first. `count` says for how many
/// `models` has room, and then how many there are.
///
/// # Safety
/// The arguments must follow the rules of this file. `dimension` has the 16 bytes of a UUID, and all of `models` must have a value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_load_models(
    dimension: *const u8,
    after_s: i64,
    models: *mut Model,
    count: *mut usize,
) -> Loaded {
    // SAFETY: as above.
    let (dimension, models, count) = unsafe {
        let models = slice::from_raw_parts_mut(models, *count);
        (&*dimension.cast::<[u8; 16]>(), models, &mut *count)
    };
    *count = 0;
    let Some(store) = MODELS.get() else {
        return Loaded::Closed;
    };
    let most = models.len();
    let result = store.load(dimension, after_s, most, |model| {
        models[*count] = model;
        *count += 1;
    });
    match result {
        Ok(()) => Loaded::Yes,
        Err(Failure::Failed) => Loaded::Failed,
        Err(Failure::Missing | Failure::Closed | Failure::Damaged) => Loaded::Closed,
    }
}

/// Closes `ml.db`. Nothing is stored or loaded from now on. It waits some seconds for the threads that still do.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_close_models() {
    if let Some(models) = MODELS.get() {
        models.close();
    }
}

fn path(bytes: &[u8]) -> &Path {
    #[cfg(unix)]
    {
        Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        Path::new(str::from_utf8(bytes).unwrap_or_default())
    }
}
