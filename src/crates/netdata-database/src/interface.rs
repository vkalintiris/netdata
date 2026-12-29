// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Agent's C code calls of the databases in Rust. `build.rs` makes `netdata-database.h` from this file, with all of its
//! comments.
//!
//! The rules for both sides:
//! - A function that is named `netdata_database_*` is written in Rust and called by C. The other way round goes through the crate
//!   `netdata-agent`.
//! - Every pointer is valid for the call that receives it and never null, unless its comment says more. The pointer of `Bytes` may be
//!   null when the length is 0.
//! - A text that C receives ends with a zero, which its length does not count. It is null if nothing is stored.
//! - Rows come one by one to a function of C, with the `data` of the call, until it returns false. It must not keep their texts.
//! - A panic never reaches C: it stops the Agent.
use crate::{
    checkpoints::Checkpoints,
    contexts,
    failure::Failure,
    meta::{self, TURNS},
    models::Models,
    settings,
    turns::Haste,
};
use netdata_agent::Bytes;
use std::{
    ffi::{c_char, c_void},
    path::Path,
    ptr, slice,
    sync::{Arc, OnceLock},
};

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

/// Stores a batch, all of it or, when it returns false, nothing. A model replaces the one of its dimension with the same `after`,
/// and those of its dimension that end more than `keep_s` before it are deleted. Then up to `prune_most` models of all dimensions
/// are deleted that begin before `prune_before_s`.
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
) -> bool {
    // SAFETY: as above.
    let models = unsafe { slice::from_raw_parts(models, count) };
    MODELS.get().is_some_and(|store| {
        let stored = store.store(models, keep_s, prune_before_s, prune_most, now_s);
        stored.is_ok()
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
        Err(_) => Loaded::Closed,
    }
}

/// Closes `ml.db`. Nothing is stored or loaded from now on. It waits some seconds for the threads that still do.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_close_models() {
    if let Some(models) = MODELS.get() {
        models.close();
    }
}

static CONTEXTS: OnceLock<contexts::Contexts> = OnceLock::new();

/// A context of a node, as Netdata Cloud knows it.
#[repr(C)]
pub struct Context {
    /// As `system.cpu`.
    pub id: Bytes,
    /// When it changed last, in seconds.
    pub version: u64,
    pub title: Bytes,
    pub chart_type: Bytes,
    pub units: Bytes,
    /// It may be null in the database.
    pub family: Bytes,
    pub priority: u64,
    /// When its data begins, in seconds.
    pub first_s: u64,
    /// When its data ends, in seconds.
    pub last_s: u64,
    pub is_deleted: bool,
}

/// A chart of a node.
#[repr(C)]
pub struct Chart {
    pub uuid: [u8; 16],
    /// Type and id, as `system.cpu`.
    pub id: Bytes,
    pub name: Bytes,
    pub context: Bytes,
    pub title: Bytes,
    pub units: Bytes,
    pub family: Bytes,
    pub priority: i64,
    /// In seconds.
    pub update_every: i64,
    pub chart_type: i64,
}

/// A dimension of a node.
#[repr(C)]
pub struct Dimension {
    pub uuid: [u8; 16],
    pub id: Bytes,
    pub name: Bytes,
    /// The type and id of its chart.
    pub chart: Bytes,
    pub context: Bytes,
    pub algorithm: i64,
    pub is_hidden: bool,
    /// Of two dimensions, the one that was made later has the larger number.
    pub order: i64,
}

/// A label of a chart.
#[repr(C)]
pub struct Label {
    pub key: Bytes,
    pub value: Bytes,
    /// Who set it.
    pub source: i64,
}

/// Whether there is such a row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub enum Found {
    /// There is.
    Yes,
    /// There is not.
    No,
    /// The database cannot say it.
    Failed,
}

/// What the cache of a connection did since it is open.
#[repr(C)]
pub struct Cache {
    /// Pages that were there.
    pub hits: u64,
    /// Pages that were read from the disk.
    pub misses: u64,
    /// Pages that had to leave before the end of their transaction.
    pub spills: u64,
    /// Pages that were written to the disk.
    pub writes: u64,
}

/// Opens `context-meta.db` in this directory. An empty name of the directory is for tests: the contexts are in memory. Only the first
/// call counts.
///
/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_open_contexts(directory: Bytes) {
    // SAFETY: the caller follows the rules above.
    let directory = unsafe { directory.get() };
    let directory = (!directory.is_empty()).then(|| path(directory));
    CONTEXTS.get_or_init(|| contexts::Contexts::open(directory));
}

/// Gives the contexts of a node to `visit`. Returns whether these were all.
///
/// # Safety
/// The arguments must follow the rules of this file. `host` has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_contexts(
    host: *const u8,
    visit: unsafe extern "C" fn(data: *mut c_void, context: *const Context) -> bool,
    data: *mut c_void,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let host = unsafe { uuid(host) };
    let mut buffer = Vec::new();
    CONTEXTS.get().is_some_and(|contexts| {
        let result = contexts.of_host(host, |context| {
            let texts = [
                context.id,
                context.title,
                context.chart_type,
                context.units,
                context.family,
            ];
            let [id, title, chart_type, units, family] = with_zeros(&mut buffer, texts);
            let context = Context {
                id,
                version: context.version,
                title,
                chart_type,
                units,
                family,
                priority: context.priority,
                first_s: context.first_s,
                last_s: context.last_s,
                is_deleted: context.is_deleted,
            };
            // SAFETY: `context` and its texts live until C returns.
            unsafe { visit(data, &context) }
        });
        result == Ok(true)
    })
}

/// Stores a context of a node with the next flush. It does not wait for the disk, so the caller may hold locks.
///
/// # Safety
/// The arguments must follow the rules of this file. `host` has the 16 bytes of a UUID. A text of `context` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_context(host: *const u8, context: *const Context) {
    // SAFETY: the caller follows the rules above.
    let (host, context) = unsafe { (uuid(host), &*context) };
    // SAFETY: as above.
    let text = |text: Bytes| (!text.data.is_null()).then(|| unsafe { text.get() });
    let context = contexts::Context {
        id: text(context.id),
        version: context.version,
        title: text(context.title),
        chart_type: text(context.chart_type),
        units: text(context.units),
        family: text(context.family),
        priority: context.priority,
        first_s: context.first_s,
        last_s: context.last_s,
        is_deleted: context.is_deleted,
    };
    if let Some(contexts) = CONTEXTS.get() {
        contexts.queue_store(host, &context);
    }
}

/// Deletes a context of a node with the next flush. It does not wait for the disk, so the caller may hold locks.
///
/// # Safety
/// The arguments must follow the rules of this file. `host` has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_delete_context(host: *const u8, id: Bytes) {
    // SAFETY: the caller follows the rules above.
    let (host, id) = unsafe { (uuid(host), id.get()) };
    if let Some(contexts) = CONTEXTS.get() {
        contexts.queue_delete(host, id);
    }
}

/// Writes the contexts that wait. `was_deleted` gets the node and the id of each context that was deleted, also of one that came
/// back, before its row changes. `is_last`: the Agent ends. Then it takes some seconds at most, and what cannot be written until
/// then or comes later is lost.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_flush_contexts(
    is_last: bool,
    was_deleted: unsafe extern "C" fn(host: *const u8, id: Bytes),
) {
    let mut buffer = Vec::new();
    let was_deleted = |host: &[u8; 16], id: &[u8]| {
        let [id] = with_zeros(&mut buffer, [Some(id)]);
        // SAFETY: both live until C returns.
        unsafe { was_deleted(host.as_ptr(), id) };
    };
    match CONTEXTS.get() {
        Some(contexts) if is_last => contexts.flush_last(was_deleted),
        Some(contexts) => contexts.flush(was_deleted),
        None => {}
    }
}

/// What the cache of the connection that writes `context-meta.db` did. Returns false when nobody knows it now.
///
/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_contexts_cache(cache: *mut Cache) -> bool {
    let Some(now) = CONTEXTS.get().and_then(contexts::Contexts::cache) else {
        return false;
    };
    // SAFETY: the caller follows the rules above.
    unsafe { cache.write(now) };
    true
}

/// Gives the charts of a node to `visit`. Returns whether these were all.
///
/// # Safety
/// The arguments must follow the rules of this file. `host` has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_charts(
    host: *const u8,
    visit: unsafe extern "C" fn(data: *mut c_void, chart: *const Chart) -> bool,
    data: *mut c_void,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let host = unsafe { uuid(host) };
    let mut buffer = Vec::new();
    meta::of_agent().is_ok_and(|charts| {
        let result = charts.charts_of_host(host, |chart| {
            let texts = [
                chart.id,
                chart.name,
                chart.context,
                chart.title,
                chart.units,
                chart.family,
            ];
            let [id, name, context, title, units, family] = with_zeros(&mut buffer, texts);
            let chart = Chart {
                uuid: chart.uuid,
                id,
                name,
                context,
                title,
                units,
                family,
                priority: chart.priority,
                update_every: chart.update_every,
                chart_type: chart.chart_type,
            };
            // SAFETY: `chart` and its texts live until C returns.
            unsafe { visit(data, &chart) }
        });
        result == Ok(true)
    })
}

/// Gives the dimensions of a node to `visit`, chart by chart, and those of a chart in the order in which they were made. Returns
/// whether these were all.
///
/// # Safety
/// The arguments must follow the rules of this file. `host` has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_dimensions(
    host: *const u8,
    visit: unsafe extern "C" fn(data: *mut c_void, dimension: *const Dimension) -> bool,
    data: *mut c_void,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let host = unsafe { uuid(host) };
    let mut buffer = Vec::new();
    meta::of_agent().is_ok_and(|charts| {
        let result = charts.dimensions_of_host(host, |dimension| {
            let texts = [
                dimension.id,
                dimension.name,
                dimension.chart,
                dimension.context,
            ];
            let [id, name, chart, context] = with_zeros(&mut buffer, texts);
            let dimension = Dimension {
                uuid: dimension.uuid,
                id,
                name,
                chart,
                context,
                algorithm: dimension.algorithm,
                is_hidden: dimension.is_hidden,
                order: dimension.order,
            };
            // SAFETY: `dimension` and its texts live until C returns.
            unsafe { visit(data, &dimension) }
        });
        result == Ok(true)
    })
}

/// Says the `order` of a dimension that is stored. It can be called while the dimensions of a node are visited.
///
/// # Safety
/// The arguments must follow the rules of this file. `dimension` has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_order_of_dimension(
    dimension: *const u8,
    order: *mut i64,
) -> Found {
    // SAFETY: the caller follows the rules above.
    let dimension = unsafe { uuid(dimension) };
    let Ok(charts) = meta::of_agent() else {
        return Found::Failed;
    };
    match charts.order_of_dimension(dimension) {
        Ok(Some(found)) => {
            // SAFETY: as above.
            unsafe { order.write(found) };
            Found::Yes
        }
        Ok(None) => Found::No,
        Err(_) => Found::Failed,
    }
}

/// Gives the labels of a chart to `visit`. Returns whether these were all.
///
/// # Safety
/// The arguments must follow the rules of this file. `chart` has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_labels(
    chart: *const u8,
    visit: unsafe extern "C" fn(data: *mut c_void, label: *const Label) -> bool,
    data: *mut c_void,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let chart = unsafe { uuid(chart) };
    let mut buffer = Vec::new();
    meta::of_agent().is_ok_and(|charts| {
        let result = charts.labels(chart, |label| {
            let [key, value] = with_zeros(&mut buffer, [label.key, label.value]);
            let source = label.source;
            let label = Label { key, value, source };
            // SAFETY: `label` and its texts live until C returns.
            unsafe { visit(data, &label) }
        });
        result == Ok(true)
    })
}

/// Closes what [`netdata_database_open_contexts`] opened. Nothing is stored or loaded from now on. It waits some seconds for the
/// threads that still do.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_close_contexts() {
    if let Some(contexts) = CONTEXTS.get() {
        contexts.close();
    }
}

/// Why `netdata-meta.db` cannot be used.
#[repr(C)]
pub struct Trouble {
    /// It is of a version that this Agent does not know any more. Nothing was changed, and another version has to open it first.
    pub is_too_old: bool,
    /// The `errno` of the system, 0 if it has nothing to do with it.
    pub os_error: i32,
    /// For the user and for the reports of failed starts. It ends with a zero, and is cut if it is too long.
    pub reason: [c_char; 512],
}

/// Opens `netdata-meta.db` in this directory. Before that it repairs a damaged one or sets it aside, if the last run asked for it; then
/// it gives the file the tables that it lacks. An empty name of the directory is for tests: that is the one in memory,
/// `file:/netdata-meta.db?vfs=memdb`. A later call closes the one of before. When this returns false, `trouble` says why, and nothing is
/// stored or loaded.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_open_meta(
    directory: Bytes,
    trouble: *mut Trouble,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let directory = unsafe { directory.get() };
    let opened = meta::open_of_agent((!directory.is_empty()).then(|| path(directory)));
    let Err(why) = opened else {
        return true;
    };
    let mut reason = [0; 512];
    let text = why.to_string();
    // the last one stays 0
    for (to, byte) in reason[..511].iter_mut().zip(text.bytes()) {
        *to = byte.cast_signed() as c_char;
    }
    let why = Trouble {
        is_too_old: why.is_too_old(),
        os_error: why.errno(),
        reason,
    };
    // SAFETY: as above.
    unsafe { trouble.write(why) };
    false
}

/// What a user can have done with the file while no Agent runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub enum Care {
    /// Reads all that is left of a damaged file into a new one.
    Repair,
    /// Gives free pages back to the disk.
    Compact,
    /// Counts what is in the tables, so that SQLite finds better ways to read them.
    Analyze,
}

/// Takes care of `netdata-meta.db` in this directory, which nobody uses. Returns false when this build cannot do it. The log has
/// whether it worked.
///
/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_care_for_meta(directory: Bytes, care: Care) -> bool {
    // SAFETY: the caller follows the rules above.
    meta::care(path(unsafe { directory.get() }), care)
}

/// Closes what [`netdata_database_open_meta`] opened. Nothing of Rust is stored or loaded from now on. It waits some seconds for the
/// threads that still do.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_close_meta() {
    if let Ok(meta) = meta::of_agent() {
        meta.close();
    }
}

/// What the cache of the connection of Rust did that writes `netdata-meta.db`. Returns false when nobody knows it now.
///
/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_meta_cache(cache: *mut Cache) -> bool {
    let Some(now) = meta::of_agent().ok().and_then(|meta| meta.cache()) else {
        return false;
    };
    // SAFETY: the caller follows the rules above.
    unsafe { cache.write(now) };
    true
}

/// Waits until the caller may write `netdata-meta.db`, on any connection. It MUST give the turn back, and MUST NOT ask for another one
/// before. `is_patient`: it writes much, so others go first, and it should end its turn when one of them waits.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_take_turn(is_patient: bool) {
    TURNS.take(if is_patient {
        Haste::Patient
    } else {
        Haste::Urgent
    });
}

/// Ends the turn, after the COMMIT.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_give_turn_back() {
    TURNS.give_back();
}

/// Whether somebody waits for the turn who is not patient.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_turn_is_wanted() -> bool {
    TURNS.is_wanted()
}

fn checkpoints() -> Option<Arc<Checkpoints>> {
    meta::of_agent().ok()?.checkpoints()
}

/// From now on a thread copies the log of `netdata-meta.db` into the file. Returns false when nobody does: the file has no log, or the
/// thread cannot work.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_start_checkpoints() -> bool {
    meta::of_agent().is_ok_and(|meta| meta.start_checkpoints())
}

/// Comes after each commit to `netdata-meta.db`, with the turn. `pages`: the size of the log. Returns whether the caller has to copy it.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_committed(pages: i32) -> bool {
    checkpoints().is_some_and(|checkpoints| checkpoints.committed(pages.into()))
}

/// Has the thread copy what is in the log now.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_ask_for_checkpoint() {
    if let Some(checkpoints) = checkpoints() {
        checkpoints.ask();
    }
}

/// For who writes much, before it takes a turn: when the log is long, waits until the thread has copied it.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_wait_for_checkpoint() {
    if let Some(checkpoints) = checkpoints() {
        checkpoints.wait();
    }
}

/// Ends the thread. SQLite copies the log itself again, as the writer has to say.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_stop_checkpoints() {
    if let Ok(meta) = meta::of_agent() {
        meta.stop_checkpoints();
    }
}

/// # Safety
/// There are 16 bytes, valid for `'a`.
unsafe fn uuid<'a>(bytes: *const u8) -> &'a [u8; 16] {
    // SAFETY: the caller follows the rule above.
    unsafe { &*bytes.cast() }
}

/// Copies them to `buffer`, each with a zero after it, as C needs them. They are valid until `buffer` changes.
fn with_zeros<const N: usize>(buffer: &mut Vec<u8>, texts: [Option<&[u8]>; N]) -> [Bytes; N] {
    buffer.clear();
    let starts = texts.map(|text| {
        let start = buffer.len();
        buffer.extend_from_slice(text?);
        buffer.push(0);
        Some(start)
    });
    let mut texts = texts.into_iter();
    starts.map(|start| match (start, texts.next().flatten()) {
        (Some(start), Some(text)) => Bytes::of(&buffer[start..start + text.len()]),
        _ => Bytes {
            data: ptr::null(),
            len: 0,
        },
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_gets_a_zero_after_each_text() {
        let mut buffer = b"from before".to_vec();
        let texts = [Some(b"ab".as_slice()), None, Some(b""), Some(b"c\0d")];
        let [first, none, empty, last] = with_zeros(&mut buffer, texts);
        assert_eq!(buffer, b"ab\0\0c\0d\0");
        assert!(none.data.is_null() && !empty.data.is_null());
        for (found, text) in [(first, "ab"), (empty, ""), (last, "c\0d")] {
            // SAFETY: `buffer` is as it was.
            assert_eq!(unsafe { found.get() }, text.as_bytes());
            // SAFETY: as above, and the zero is there too.
            assert_eq!(unsafe { *found.data.add(found.len) }, 0);
        }
    }
}
