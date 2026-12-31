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
    charts,
    cleanup::{self, CleanUp},
    contexts,
    database::turn,
    failure::Failure,
    library,
    meta::{self, Meta},
    models::Models,
    nodes, registry, scan, settings, told,
};
use netdata_agent::Bytes;
use rusqlite::ffi;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    path::Path,
    ptr, slice,
    sync::{Mutex, OnceLock},
    time::Duration,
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

/// Starts SQLite with these settings, of which only those of the first call count. Comes before a file is opened. Returns false when
/// SQLite cannot be used. The log has why.
///
/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_start(settings: *const Settings) -> bool {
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
    library::start()
}

/// The version of SQLite, as `3.44.0`. It can come before the start, and stays valid.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_sqlite_version() -> *const c_char {
    // SAFETY: it only gives a constant.
    unsafe { ffi::sqlite3_libversion() }
}

/// How many bytes SQLite has now, for all files.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_memory() -> i64 {
    library::memory()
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
    /// The file could not be opened yet. Ask for this dimension again.
    Later,
    /// No question will work until the Agent starts again.
    Closed,
}

/// Opens `ml.db` in this directory, after it set a damaged one aside. `now_us` gets into the name of that one. When the file cannot
/// be opened, those that store and load try it again. Only the first call counts.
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

/// The Agent ends, and has only some time to store the last models: from now on [`netdata_database_store_models`] does nothing else that
/// needs the disk, as giving free pages back to it.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_store_models_only() {
    if let Some(store) = MODELS.get() {
        store.store_only();
    }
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
        Err(Failure::NotOpenYet) => Loaded::Later,
        Err(_) => Loaded::Closed,
    }
}

/// How the closing of a file ended.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closing {
    /// It is closed, or never was open.
    Done,
    /// It stays open, because a thread still uses it.
    InUse,
    /// It stays open, because the disk needs longer than there is time. The next start replays its log.
    NoTime,
}

/// Closes `ml.db`. Nothing is stored or loaded from now on. It waits some seconds for the threads that still do, and `most_ms`
/// milliseconds for the disk.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_close_models(most_ms: u64) -> Closing {
    MODELS.get().map_or(Closing::Done, |models| {
        models.close(Duration::from_millis(most_ms))
    })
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

/// Writes the contexts that wait. For each one that was deleted, also if it came back, `netdata-meta.db` first notes that its
/// dimensions need a look, as [`netdata_database_schedule_contexts`]. `is_last`: the Agent ends. Then it takes some seconds at most,
/// and what cannot be written until then or comes later is lost. `is_meta_stuck`: a thread that writes `netdata-meta.db` was given up,
/// and it would be waited for. The clean-up of all dimensions finds later what is not noted.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_flush_contexts(is_last: bool, is_meta_stuck: bool) {
    let was_deleted = |host: &[u8; 16], id: &[u8]| {
        if !is_meta_stuck && let Ok(meta) = meta::of_agent() {
            cleanup::schedule_contexts(&meta, &[(*host, id)], &|| true);
        }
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
/// threads that still do, and `most_ms` milliseconds for the disk.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_close_contexts(most_ms: u64) -> Closing {
    CONTEXTS.get().map_or(Closing::Done, |contexts| {
        contexts.close(Duration::from_millis(most_ms))
    })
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

/// Closes what [`netdata_database_open_meta`] opened. Nothing is stored or loaded from now on. It waits some seconds for the threads
/// that still do, and `most_ms` milliseconds for the disk.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_close_meta(most_ms: u64) -> Closing {
    meta::of_agent().map_or(Closing::Done, |meta| {
        meta.close(Duration::from_millis(most_ms))
    })
}

/// What the cache of the connection that writes `netdata-meta.db` did. Returns false when nobody knows it now.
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

/// A node.
#[repr(C)]
pub struct Node {
    pub uuid: [u8; 16],
    /// Without it nothing is stored.
    pub hostname: Bytes,
    pub registry_hostname: Bytes,
    pub os: Bytes,
    pub timezone: Bytes,
    pub abbrev_timezone: Bytes,
    pub program_name: Bytes,
    pub program_version: Bytes,
    /// In seconds.
    pub update_every: i64,
    /// In seconds.
    pub utc_offset: i64,
    /// How many Agents are between the node and this one: 0 for the own node.
    pub hops: i64,
    pub memory_mode: i64,
    pub entries: i64,
    pub has_health: bool,
    /// In seconds.
    pub last_connected_s: i64,
}

/// A part of the system information of a node.
#[repr(C)]
pub struct Info {
    /// As `NETDATA_HOST_OS_NAME`.
    pub key: Bytes,
    pub value: Bytes,
}

/// A node that an earlier run stored.
#[repr(C)]
pub struct ArchivedNode {
    pub uuid: [u8; 16],
    pub hostname: Bytes,
    pub registry_hostname: Bytes,
    pub os: Bytes,
    pub timezone: Bytes,
    pub abbrev_timezone: Bytes,
    pub program_name: Bytes,
    pub program_version: Bytes,
    /// In seconds.
    pub update_every: i64,
    /// In seconds.
    pub utc_offset: i64,
    /// How many Agents are between the node and this one.
    pub hops: i64,
    pub entries: i64,
    /// In seconds.
    pub last_connected_s: i64,
    pub is_ephemeral: bool,
    /// Whether Netdata Cloud has given it an id.
    pub is_registered: bool,
    pub info: *const Info,
    pub info_count: usize,
    pub labels: *const Label,
    pub label_count: usize,
}

/// What the Agent notes how long it took.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub enum AgentEvent {
    // the numbers are in the files of users
    Start = 1,
    End = 2,
}

fn with_meta<T>(work: impl FnOnce(&Meta) -> Result<T, Failure>) -> Result<T, Failure> {
    work(&*meta::of_agent()?)
}

/// Stores a node in place of its earlier row. A text that is null becomes the default of its column. Returns whether it is stored.
///
/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_node(node: *const Node) -> bool {
    // SAFETY: the caller follows the rules above.
    let node = unsafe { node_of_c(&*node) };
    with_meta(|meta| meta.store_node(&node)).is_ok()
}

/// Stores the system information of a node, all of it or, when it returns false, nothing.
///
/// # Safety
/// The arguments must follow the rules of this file. `node` has the 16 bytes of a UUID, and `info` has `count` parts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_node_info(
    node: *const u8,
    info: *const Info,
    count: usize,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let (node, info) = unsafe { (uuid(node), slice::from_raw_parts(info, count)) };
    // SAFETY: as above.
    let pair = |info: &Info| unsafe { (info.key.get(), info.value.get()) };
    let info: Vec<_> = info.iter().map(pair).collect();
    with_meta(|meta| meta.store_node_info(node, &info, told::time_of_day_s())).is_ok()
}

/// Stores these labels of a node in place of all that it has. When it returns false, the node has those of before.
///
/// # Safety
/// The arguments must follow the rules of this file. `node` has the 16 bytes of a UUID, and `labels` has `count` labels.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_node_labels(
    node: *const u8,
    labels: *const Label,
    count: usize,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let (node, labels) = unsafe { (uuid(node), slice::from_raw_parts(labels, count)) };
    // SAFETY: as above.
    let label = |label: &Label| unsafe { label_of_c(label) };
    let labels: Vec<_> = labels.iter().map(label).collect();
    with_meta(|meta| meta.store_node_labels(node, &labels, told::time_of_day_s())).is_ok()
}

/// Stores one label of a node, which keeps its other ones. Returns whether it is stored.
///
/// # Safety
/// The arguments must follow the rules of this file. `node` has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_node_label(
    node: *const u8,
    label: *const Label,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let (node, label) = unsafe { (uuid(node), label_of_c(&*label)) };
    with_meta(|meta| meta.store_node_label(node, &label, told::time_of_day_s())).is_ok()
}

/// Stores with a node the claim of this Agent, which is null if it has none. Returns whether it is stored.
///
/// # Safety
/// The arguments must follow the rules of this file. Both have the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_claim(node: *const u8, claim: *const u8) -> bool {
    // SAFETY: the caller follows the rules above.
    let (node, claim) = unsafe { (uuid(node), uuid_if_any(claim)) };
    with_meta(|meta| meta.store_claim(node, claim, told::time_of_day_s())).is_ok()
}

/// Stores the id that Netdata Cloud gave a node, if the node is stored. Returns false after a failure.
///
/// # Safety
/// The arguments must follow the rules of this file. Both have the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_set_node_id(node: *const u8, id: *const u8) -> bool {
    // SAFETY: the caller follows the rules above.
    let (node, id) = unsafe { (uuid(node), uuid(id)) };
    with_meta(|meta| meta.set_node_id(node, id)).is_ok()
}

/// Takes the ids of Netdata Cloud away from all nodes, when `own`, the node of this Agent, was stored with another claim than this
/// one, or when `claim` is null: there is none any more. It MUST come before `netdata_database_store_claim`. Returns false after a
/// failure.
///
/// # Safety
/// The arguments must follow the rules of this file. Both have the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_forget_node_ids(
    own: *const u8,
    claim: *const u8,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let (own, claim) = unsafe { (uuid(own), uuid_if_any(claim)) };
    with_meta(|meta| meta.forget_node_ids(own, claim)).is_ok()
}

/// Takes the id of Netdata Cloud away from a node. If it is ephemeral, the next start leaves it out. Returns false after a failure.
///
/// # Safety
/// The argument must follow the rules of this file. It has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_unregister_node(node: *const u8) -> bool {
    // SAFETY: the caller follows the rules above.
    let node = unsafe { uuid(node) };
    with_meta(|meta| meta.unregister_node(node)).is_ok()
}

/// Says which node is that of this Agent. The one of an earlier machine GUID becomes a child. Returns false after a failure.
///
/// # Safety
/// The argument must follow the rules of this file. It has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_own_node(node: *const u8) -> bool {
    // SAFETY: the caller follows the rules above.
    let node = unsafe { uuid(node) };
    with_meta(|meta| meta.own_node(node)).is_ok()
}

/// Writes the id that Netdata Cloud gave a node to `id`. Returns false if there is none, or nobody can say it.
///
/// # Safety
/// The arguments must follow the rules of this file. Both have the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_node_id(node: *const u8, id: *mut u8) -> bool {
    // SAFETY: the caller follows the rules above.
    let node = unsafe { uuid(node) };
    let Ok(Some(found)) = with_meta(|meta| meta.node_id(node)) else {
        return false;
    };
    // SAFETY: as above.
    unsafe { id.cast::<[u8; 16]>().write(found) };
    true
}

/// Gives all nodes but that of this Agent to `visit`, which can call all functions here. Returns false if nodes or parts of them are
/// left out, because they cannot be read.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_archived_nodes(
    visit: unsafe extern "C" fn(data: *mut c_void, node: *const ArchivedNode),
    data: *mut c_void,
) -> bool {
    let give = |node: &nodes::ArchivedNode| {
        with_node_for_c(node, |node| {
            // SAFETY: `node` and all that it has live until C returns.
            unsafe { visit(data, node) }
        });
    };
    with_meta(|meta| meta.archived_nodes(give)).is_ok()
}

/// Gives all nodes that have an id of Netdata Cloud to `visit`, which can call all functions here. Both are the 16 bytes of a UUID.
/// Returns false if some are left out, because they cannot be read.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_node_ids(
    visit: unsafe extern "C" fn(data: *mut c_void, node: *const u8, id: *const u8),
    data: *mut c_void,
) -> bool {
    let give = |node: &[u8; 16], id: &[u8; 16]| {
        // SAFETY: both live until C returns.
        unsafe { visit(data, node.as_ptr(), id.as_ptr()) }
    };
    with_meta(|meta| meta.node_ids(give)).is_ok()
}

/// Gives the 16 bytes of the UUID of each node with this hostname to `visit`, which can call all functions here. A hostname that is
/// null is that of all nodes. Returns false if some are left out, because they cannot be read.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_nodes_named(
    hostname: Bytes,
    visit: unsafe extern "C" fn(data: *mut c_void, node: *const u8),
    data: *mut c_void,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let hostname = unsafe { text_if_any(hostname) };
    let give = |node: &[u8; 16]| {
        // SAFETY: it lives until C returns.
        unsafe { visit(data, node.as_ptr()) }
    };
    with_meta(|meta| meta.nodes_named(hostname, give)).is_ok()
}

/// Notes how long a start or an end of this version of the Agent took, in microseconds.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_add_agent_event(
    event: AgentEvent,
    version: Bytes,
    took_us: i64,
) {
    // SAFETY: the caller follows the rules above.
    let version = unsafe { version.get() };
    // the log has what does not work
    let _ = with_meta(|meta| meta.add_agent_event(event, version, took_us, told::time_of_day_s()));
}

/// How long the starts or ends of the Agent usually take, in microseconds, 0 if nobody knows. Only the first call for each of the two
/// reads the database, and all others get the same number. So it comes once before there are threads that may not wait for the disk.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_median_of_agent_event(event: AgentEvent) -> u64 {
    with_meta(|meta| Ok(meta.median_of_agent_event(event))).unwrap_or_default()
}

/// Deletes the events of the Agent that are older than 30 days.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_clean_agent_events() {
    // the log has what does not work
    let _ = with_meta(|meta| meta.clean_agent_events(told::time_of_day_s()));
}

/// # Safety
/// The texts follow the rules of this file, and stay valid for `'a`.
unsafe fn node_of_c(node: &Node) -> nodes::Node<'_> {
    // SAFETY: the caller follows the rule above.
    let text = |text: Bytes| unsafe { text_if_any(text) };
    nodes::Node {
        uuid: &node.uuid,
        hostname: text(node.hostname),
        registry_hostname: text(node.registry_hostname),
        os: text(node.os),
        timezone: text(node.timezone),
        abbrev_timezone: text(node.abbrev_timezone),
        program_name: text(node.program_name),
        program_version: text(node.program_version),
        update_every: node.update_every,
        utc_offset: node.utc_offset,
        hops: node.hops,
        memory_mode: node.memory_mode,
        entries: node.entries,
        has_health: node.has_health,
        last_connected_s: node.last_connected_s,
    }
}

/// # Safety
/// The texts follow the rules of this file, and stay valid for `'a`.
unsafe fn label_of_c<'a>(label: &Label) -> charts::Label<'a> {
    // SAFETY: the caller follows the rule above.
    let [key, value] = [label.key, label.value].map(|text| unsafe { text_if_any(text) });
    let source = label.source;
    charts::Label { key, value, source }
}

/// Gives the node to `visit` in the form that C knows. Nothing of it is valid afterwards.
fn with_node_for_c(node: &nodes::ArchivedNode, visit: impl FnOnce(&ArchivedNode)) {
    let if_any = |text: &Option<CString>| {
        let none = Bytes {
            data: ptr::null(),
            len: 0,
        };
        text.as_deref().map_or(none, text_for_c)
    };
    let info = node.info.iter().map(|(key, value)| Info {
        key: text_for_c(key),
        value: text_for_c(value),
    });
    let info: Vec<_> = info.collect();
    let labels = node.labels.iter().map(|(key, value, source)| Label {
        key: text_for_c(key),
        value: text_for_c(value),
        source: *source,
    });
    let labels: Vec<_> = labels.collect();
    visit(&ArchivedNode {
        uuid: node.uuid,
        hostname: if_any(&node.hostname),
        registry_hostname: if_any(&node.registry_hostname),
        os: if_any(&node.os),
        timezone: if_any(&node.timezone),
        abbrev_timezone: if_any(&node.abbrev_timezone),
        program_name: if_any(&node.program_name),
        program_version: if_any(&node.program_version),
        update_every: node.update_every,
        utc_offset: node.utc_offset,
        hops: node.hops,
        entries: node.entries,
        last_connected_s: node.last_connected_s,
        is_ephemeral: node.is_ephemeral,
        is_registered: node.is_registered,
        info: info.as_ptr(),
        info_count: info.len(),
        labels: labels.as_ptr(),
        label_count: labels.len(),
    });
}

/// With the zero after it, which the length does not count.
fn text_for_c(text: &CStr) -> Bytes {
    let len = text.count_bytes();
    let data = text.to_bytes_with_nul().as_ptr();
    Bytes { data, len }
}

/// `None` for one that is null.
///
/// # Safety
/// It follows the rules of this file, and stays valid for `'a`.
unsafe fn text_if_any<'a>(text: Bytes) -> Option<&'a [u8]> {
    // SAFETY: the caller follows the rule above.
    (!text.data.is_null()).then(|| unsafe { text.get() })
}

/// # Safety
/// It is null, or there are 16 bytes, valid for `'a`.
unsafe fn uuid_if_any<'a>(bytes: *const u8) -> Option<&'a [u8; 16]> {
    // SAFETY: the caller follows the rule above.
    (!bytes.is_null()).then(|| unsafe { uuid(bytes) })
}

/// From now on a thread copies the log of `netdata-meta.db` into the file. SQLite alone has whoever writes the 1000th page copy the
/// log, and all others wait for that, for example an alert.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_start_checkpoints() {
    if let Ok(meta) = meta::of_agent() {
        meta.start_checkpoints();
    }
}

/// Has the thread copy what is in the log now.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_ask_for_checkpoint() {
    let checkpoints = meta::of_agent().ok().and_then(|meta| meta.checkpoints());
    if let Some(checkpoints) = checkpoints {
        checkpoints.ask();
    }
}

/// Ends the thread. Whoever writes copies the log again, unless [`netdata_database_keep_meta_log`] came before. Returns false when the
/// disk keeps the thread for more than some seconds: it still runs then.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_stop_checkpoints() -> bool {
    meta::of_agent().map_or(true, |meta| meta.stop_checkpoints())
}

/// The Agent ends, and has only some time to store what waits: until `netdata-meta.db` is closed, nobody copies its log into the file
/// any more. On a slow disk that takes long. It does not wait for a thread that writes. Returns false when there is no such database.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_keep_meta_log() -> bool {
    meta::of_agent().is_ok_and(|meta| {
        meta.keep_log();
        true
    })
}

/// The charts of one node, while METASYNC stores them.
pub struct Scan {
    scan: scan::Scan,
}

/// A chart as it is in memory now.
#[repr(C)]
pub struct LiveChart {
    pub uuid: [u8; 16],
    /// Its type, the `system` of `system.cpu`.
    pub kind: Bytes,
    /// The `cpu` of `system.cpu`.
    pub id: Bytes,
    /// Without the type, as the id. Empty if it has none.
    pub name: Bytes,
    pub family: Bytes,
    pub context: Bytes,
    pub title: Bytes,
    pub units: Bytes,
    pub plugin: Bytes,
    pub module: Bytes,
    pub priority: i64,
    /// In seconds.
    pub update_every: i64,
    pub chart_type: i64,
    pub memory_mode: i64,
    /// How many samples of a dimension are in memory.
    pub entries: i64,
}

/// A dimension as it is in memory now.
#[repr(C)]
pub struct LiveDimension {
    pub uuid: [u8; 16],
    /// The UUID of its chart.
    pub chart: [u8; 16],
    pub id: Bytes,
    pub name: Bytes,
    pub multiplier: i64,
    pub divisor: i64,
    pub algorithm: i64,
    pub is_hidden: bool,
}

/// Begins to store charts of a node. Waits while others write, and while the log is long. The caller has the turn from now on: until
/// [`netdata_database_end_scan`], which MUST come, its thread MUST NOT write `netdata-meta.db` in another way, nor give the scan to
/// another thread. Returns null when the database is not open.
///
/// # Safety
/// The argument must follow the rules of this file. `host` has the 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_begin_scan(host: *const u8) -> *mut Scan {
    // SAFETY: the caller follows the rules above.
    let host = unsafe { uuid(host) };
    let scan = meta::of_agent().and_then(|meta| meta.scan(host));
    scan.map_or(ptr::null_mut(), |scan| {
        Box::into_raw(Box::new(Scan { scan }))
    })
}

/// Stores a chart, or its new values. When this returns false it is not stored, and the others of the scan can go on.
///
/// # Safety
/// The arguments must follow the rules of this file, and `scan` must not have ended.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_chart(
    scan: *mut Scan,
    chart: *const LiveChart,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let (scan, chart) = unsafe { (&mut (*scan).scan, &*chart) };
    // SAFETY: as above.
    let text = |text: Bytes| unsafe { text.get() };
    let chart = scan::Chart {
        uuid: chart.uuid,
        kind: text(chart.kind),
        id: text(chart.id),
        name: text(chart.name),
        family: text(chart.family),
        context: text(chart.context),
        title: text(chart.title),
        units: text(chart.units),
        plugin: text(chart.plugin),
        module: text(chart.module),
        priority: chart.priority,
        update_every: chart.update_every,
        chart_type: chart.chart_type,
        memory_mode: chart.memory_mode,
        entries: chart.entries,
    };
    scan.store_chart(&chart).is_ok()
}

/// Stores the labels of a chart. Those that it does not have any more stay. When this returns false, all of them have to come again.
///
/// # Safety
/// The arguments must follow the rules of this file, `scan` must not have ended, and `labels` must have `count` labels. `chart` has the
/// 16 bytes of a UUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_chart_labels(
    scan: *mut Scan,
    chart: *const u8,
    labels: *const Label,
    count: usize,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let (scan, chart, labels) = unsafe {
        let labels = slice::from_raw_parts(labels, count);
        (&mut (*scan).scan, uuid(chart), labels)
    };
    // SAFETY: as above.
    let text = |text: Bytes| unsafe { text.get() };
    let labels = labels.iter().map(|label| scan::Label {
        key: text(label.key),
        value: text(label.value),
        source: label.source,
    });
    scan.store_labels(chart, labels).is_ok()
}

/// Stores a dimension, or its new values. When this returns false it is not stored, and the others of the scan can go on.
///
/// # Safety
/// The arguments must follow the rules of this file, and `scan` must not have ended.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_store_dimension(
    scan: *mut Scan,
    dimension: *const LiveDimension,
) -> bool {
    // SAFETY: the caller follows the rules above.
    let (scan, dimension) = unsafe { (&mut (*scan).scan, &*dimension) };
    // SAFETY: as above.
    let (id, name) = unsafe { (dimension.id.get(), dimension.name.get()) };
    let dimension = scan::Dimension {
        uuid: dimension.uuid,
        chart: dimension.chart,
        id,
        name,
        multiplier: dimension.multiplier,
        divisor: dimension.divisor,
        algorithm: dimension.algorithm,
        is_hidden: dimension.is_hidden,
    };
    scan.store_dimension(&dimension).is_ok()
}

/// Comes between two rows. Lets those write who wait for it, if there are any. After [`netdata_database_keep_meta_log`] it also
/// commits from time to time, so that the end of the scan takes only a moment.
///
/// # Safety
/// `scan` must not have ended.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_let_others_write(scan: *mut Scan) {
    // SAFETY: the caller follows the rule above.
    unsafe { &mut (*scan).scan }.let_others_write();
}

/// Ends the scan and the turn, and frees `scan`. Returns whether everything is stored that was said to be. If not, a part of the rows
/// is lost and nobody knows which, so all of the node have to come again.
///
/// # Safety
/// `scan` must not have ended.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_end_scan(scan: *mut Scan) -> bool {
    // SAFETY: `netdata_database_begin_scan` made it, and the caller does not use it again.
    unsafe { Box::from_raw(scan) }.scan.end()
}

/// What a pass goes through.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub enum Leftover {
    /// Those without stored samples. The last one of a chart takes the chart with it, and that its labels.
    Dimensions,
    /// Those without a dimension.
    Charts,
    /// Those without a chart.
    ChartLabels,
}

/// Whether something goes on.
pub type GoesOn = unsafe extern "C" fn() -> bool;

/// A context of a node.
#[repr(C)]
pub struct ContextOfHost {
    /// The UUID of the node.
    pub host: [u8; 16],
    /// As `system.cpu`.
    pub context: Bytes,
}

static CLEAN_UP: Mutex<CleanUp> = Mutex::new(CleanUp::new());

/// Whether it is time to look for rows of `netdata-meta.db` that nobody needs, and writes for which ones. The first time is half an
/// hour after the first call.
///
/// # Safety
/// The argument must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_clean_up_is_due(what: *mut Leftover) -> bool {
    let Ok(meta) = meta::of_agent() else {
        return false;
    };
    let Some(due) = turn(&CLEAN_UP).due(&meta) else {
        return false;
    };
    // SAFETY: the caller follows the rules above.
    unsafe { what.write(due) };
    true
}

/// Goes through the rows that [`netdata_database_clean_up_is_due`] said, and deletes those that nobody needs. It ends after some
/// seconds, or soon after `goes_on` says no, and goes on from there the next time. What cannot be read, or what the Agent cannot
/// tell, stays. The caller is the thread that stores charts and dimensions.
///
/// # Safety
/// The arguments must follow the rules of this file. `goes_on` MUST NOT use a database.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_clean_up(what: Leftover, goes_on: GoesOn) {
    if let Ok(meta) = meta::of_agent() {
        turn(&CLEAN_UP).go_on(&meta, what, &asks(goes_on));
    }
}

/// Deletes the dimensions without stored samples in the contexts of this node that wait for it, see
/// [`netdata_database_schedule_contexts`]. A context goes on waiting until all of its dimensions were looked at: when something
/// fails, when `goes_on` says no, or when the log of the file gets too long. The caller is the thread that stores charts and
/// dimensions.
///
/// # Safety
/// The arguments must follow the rules of this file. `host` has the 16 bytes of a UUID, and `goes_on` MUST NOT use a database.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_clean_contexts(host: *const u8, goes_on: GoesOn) {
    // SAFETY: the caller follows the rules above.
    let host = unsafe { uuid(host) };
    if let Ok(meta) = meta::of_agent() {
        cleanup::clean_contexts(&meta, host, &asks(goes_on));
    }
}

/// Whether the log of `netdata-meta.db` is short enough for [`netdata_database_clean_contexts`], which makes it longer.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_log_is_short() -> bool {
    meta::of_agent().is_ok_and(|meta| cleanup::has_short_log(&meta))
}

/// Has [`netdata_database_clean_contexts`] look at these contexts. Those are left out that come after `goes_on` says no.
///
/// # Safety
/// The arguments must follow the rules of this file. There are `count` contexts, and `goes_on` MUST NOT use a database.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_schedule_contexts(
    contexts: *const ContextOfHost,
    count: usize,
    goes_on: GoesOn,
) {
    // SAFETY: the caller follows the rules above.
    let contexts = unsafe { slice::from_raw_parts(contexts, count) }.iter();
    // SAFETY: as above.
    let contexts = contexts.map(|one| (one.host, unsafe { one.context.get() }));
    let contexts: Vec<_> = contexts.collect();
    if let Ok(meta) = meta::of_agent() {
        cleanup::schedule_contexts(&meta, &contexts, &asks(goes_on));
    }
}

/// Deletes these dimensions, and with the last one of a chart that chart and its labels. `are_gone`: the caller knows that none has
/// stored samples. Otherwise those stay that have some, or of which the Agent cannot tell. Those are left out that come after
/// `goes_on` says no. The caller is the thread that stores charts and dimensions, and does that afterwards: one of these may be back.
///
/// # Safety
/// The arguments must follow the rules of this file. There are `count` UUIDs, and `goes_on` MUST NOT use a database.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_delete_dimensions(
    dimensions: *const [u8; 16],
    count: usize,
    are_gone: bool,
    goes_on: GoesOn,
) {
    // SAFETY: the caller follows the rules above.
    let dimensions = unsafe { slice::from_raw_parts(dimensions, count) };
    if let Ok(meta) = meta::of_agent() {
        cleanup::delete_freed_dimensions(&meta, dimensions, are_gone, &asks(goes_on));
    }
}

/// Deletes what is left of nodes, and of alerts, in the tables of the alerts.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_clean_health() {
    if let Ok(meta) = meta::of_agent() {
        cleanup::clean_health(&meta);
    }
}

/// Gives free pages of `netdata-meta.db` back to the disk, if there are many, at most once a minute.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_database_shrink_meta() {
    if let Ok(meta) = meta::of_agent() {
        turn(&CLEAN_UP).shrink(&meta);
    }
}

/// Gives the UUIDs of all dimensions to `visit`, in blocks and in no order. It may take long, and nobody waits for it. Returns false
/// when some are missing, because they cannot be read.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_database_all_dimensions(
    visit: unsafe extern "C" fn(data: *mut c_void, dimensions: *const [u8; 16], count: usize),
    data: *mut c_void,
) -> bool {
    meta::of_agent().is_ok_and(|meta| {
        let all = registry::all_dimensions(&meta, |block| {
            // SAFETY: the block lives until C returns.
            unsafe { visit(data, block.as_ptr(), block.len()) };
        });
        all.is_ok()
    })
}

fn asks(goes_on: GoesOn) -> impl Fn() -> bool {
    // SAFETY: the function has no conditions. The caller of Rust gave it for this call.
    move || unsafe { goes_on() }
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

    /// As when a worker that writes was given up.
    #[test]
    fn the_last_flush_does_not_wait_for_a_write_that_is_stuck() {
        let _alone = meta::without_that_of_the_agent();
        crate::settings::set_usual();
        let directory = tempfile::TempDir::new().unwrap();
        assert!(meta::open_of_agent(Some(directory.path())).is_ok());
        let contexts = CONTEXTS.get_or_init(|| contexts::Contexts::open(Some(directory.path())));
        contexts.queue_delete(&[1; 16], b"gone");
        let limit = std::time::Duration::from_secs(5);
        let (begun, has_begun) = std::sync::mpsc::channel();
        let (end, may_end) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let stuck = meta::of_agent().unwrap().write(|_| {
                    begun.send(()).unwrap();
                    let _ = may_end.recv_timeout(limit);
                    Ok(())
                });
                assert!(stuck.is_ok());
            });
            has_begun.recv().unwrap();
            let start = std::time::Instant::now();
            netdata_database_flush_contexts(true, true);
            assert!(start.elapsed() < limit);
            end.send(()).unwrap();
        });
    }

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

    fn bytes(text: &'static CStr) -> Bytes {
        text_for_c(text)
    }

    #[test]
    fn a_node_of_c_keeps_each_value_in_its_place() {
        let none = Bytes {
            data: ptr::null(),
            len: 0,
        };
        let node = Node {
            uuid: [7; 16],
            hostname: bytes(c"hostname"),
            registry_hostname: bytes(c"registry"),
            os: bytes(c"os"),
            timezone: bytes(c""),
            abbrev_timezone: none,
            program_name: bytes(c"program"),
            program_version: bytes(c"version"),
            update_every: 1,
            utc_offset: 2,
            hops: 3,
            memory_mode: 4,
            entries: 5,
            has_health: true,
            last_connected_s: 6,
        };
        let expected = nodes::Node {
            uuid: &[7; 16],
            hostname: Some(b"hostname"),
            registry_hostname: Some(b"registry"),
            os: Some(b"os"),
            timezone: Some(b""),
            abbrev_timezone: None,
            program_name: Some(b"program"),
            program_version: Some(b"version"),
            update_every: 1,
            utc_offset: 2,
            hops: 3,
            memory_mode: 4,
            entries: 5,
            has_health: true,
            last_connected_s: 6,
        };
        // SAFETY: the texts are constants.
        assert_eq!(unsafe { node_of_c(&node) }, expected);
    }

    #[test]
    fn c_gets_each_value_of_an_archived_node_in_its_place() {
        let text = |text: &CStr| Some(text.to_owned());
        let node = nodes::ArchivedNode {
            uuid: [7; 16],
            hostname: text(c"hostname"),
            registry_hostname: text(c"registry"),
            os: text(c"os"),
            timezone: text(c""),
            abbrev_timezone: None,
            program_name: text(c"program"),
            program_version: text(c"version"),
            update_every: 1,
            utc_offset: 2,
            hops: 3,
            entries: 4,
            last_connected_s: 5,
            is_ephemeral: true,
            is_registered: false,
            info: vec![(c"key".into(), c"value".into())],
            labels: vec![
                (c"label".into(), c"its value".into(), 6),
                (c"b".into(), c"".into(), 7),
            ],
        };
        // as C reads them
        let text = |text: Bytes| {
            // SAFETY: it is null or ends with a zero, and `node` lives long enough.
            (!text.data.is_null()).then(|| unsafe { CStr::from_ptr(text.data.cast()) })
        };
        with_node_for_c(&node, |of_c| {
            let texts = [
                (of_c.hostname, &node.hostname),
                (of_c.registry_hostname, &node.registry_hostname),
                (of_c.os, &node.os),
                (of_c.timezone, &node.timezone),
                (of_c.abbrev_timezone, &node.abbrev_timezone),
                (of_c.program_name, &node.program_name),
                (of_c.program_version, &node.program_version),
            ];
            for (found, expected) in texts {
                assert_eq!(text(found), expected.as_deref());
                assert_eq!(found.len, expected.as_deref().map_or(0, CStr::count_bytes));
            }
            let numbers = [
                of_c.update_every,
                of_c.utc_offset,
                of_c.hops,
                of_c.entries,
                of_c.last_connected_s,
            ];
            assert_eq!((of_c.uuid, numbers), (node.uuid, [1, 2, 3, 4, 5]));
            assert_eq!((of_c.is_ephemeral, of_c.is_registered), (true, false));
            // SAFETY: there are so many of both, as long as this runs.
            let (info, labels) = unsafe {
                (
                    slice::from_raw_parts(of_c.info, of_c.info_count),
                    slice::from_raw_parts(of_c.labels, of_c.label_count),
                )
            };
            let info: Vec<_> = info
                .iter()
                .map(|one| (text(one.key), text(one.value)))
                .collect();
            assert_eq!(info, [(Some(c"key"), Some(c"value"))]);
            let labels = labels
                .iter()
                .map(|one| (text(one.key), text(one.value), one.source));
            let expected = [
                (Some(c"label"), Some(c"its value"), 6),
                (Some(c"b"), Some(c""), 7),
            ];
            assert_eq!(labels.collect::<Vec<_>>(), expected);
        });
    }
}
