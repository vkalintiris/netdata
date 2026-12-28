// SPDX-License-Identifier: GPL-3.0-or-later
//! What the alert rules in Rust and the Agent's C code call of each other. `build.rs` makes `netdata-alerts.h` from
//! `src/interface.rs`, with all of its comments. The C side is `src/health/alert-rules.c`.
//!
//! The rules for both sides:
//! - A function that is named `netdata_alerts_*` is written in Rust and called by C, one that is named `nd_alerts_*` the other
//!   way round.
//! - There is one engine for all nodes, with one lock. Rust holds it when it calls `nd_alerts_*`, so these MUST NOT call
//!   `netdata_alerts_*`, and who calls `netdata_alerts_*` MUST NOT hold a lock of the Agent.
//! - The threads that show alerts get them, and the log, from the crate `netdata-health`, see `log.rs`.
//! - `netdata_alerts_configure` never waits for a run either. `nd_alerts_list` calls it, by way of the dynamic configuration, and
//!   is the only function that may do so.
//! - Every pointer is valid for the call that receives it and never null, unless its comment says more. A text is UTF-8 without
//!   a terminator. The pointer of `Bytes` may be null when the length is 0.
//! - `_ms` is milliseconds. A time is counted from 1970.
//! - A panic never reaches C. The rules stop then, until the files are loaded again.
use crate::{config, entry, log::Log, prometheus::Endpoint, readers};
use netdata_health::{Bytes, TextVisitor, others};
use netdata_promql::Settings;
use std::ffi::c_void;

/// # Safety
/// The text must be valid.
pub(crate) unsafe fn string(text: Bytes) -> String {
    // SAFETY: the caller promises it.
    String::from_utf8_lossy(unsafe { text.get() }).into_owned()
}

#[repr(C)]
pub struct Options {
    /// The directory with the rule files of the user.
    pub user: Bytes,
    /// That of the package. Empty when its rules are not wanted.
    pub stock: Bytes,
    /// How long the log of transitions is kept.
    pub retention_ms: i64,
    /// The number of the first alert, when there was none before.
    pub first_number: u32,
    /// Who gets the messages of a rule without `notify`.
    pub default_recipient: Bytes,
}

/// A node, when the rules run.
#[repr(C)]
pub struct Node {
    pub guid: Bytes,
    pub name: Bytes,
    /// Alerts are not switched off for it. Says nothing about a node that is offline.
    pub has_health: bool,
    /// Its alerts are evaluated now: it is online, and its data is complete.
    pub runs: bool,
    pub is_online: bool,
    pub online_since_ms: i64,
    /// Netdata Cloud knows it, and gets its alerts.
    pub is_in_cloud: bool,
}

#[cfg(feature = "agent-tests")]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Level {
    Clear,
    Warning,
    Critical,
}

/// What an alert is about, for the trace of a test.
#[cfg(feature = "agent-tests")]
#[repr(C)]
pub struct About {
    pub name: Bytes,
    /// The GUID of the node.
    pub node: Bytes,
    pub context: Bytes,
    /// A chart or a text that no chart has. Empty when all charts of the context on the node are meant.
    pub chart: Bytes,
    pub chart_name: Bytes,
    pub unit: Bytes,
    /// Both can be empty.
    pub summary: Bytes,
    pub info: Bytes,
    /// Who is told. Empty for the default.
    pub recipient: Bytes,
    pub class: Bytes,
    pub component: Bytes,
    pub r#type: Bytes,
}

/// The level of an alert changed.
#[cfg(feature = "agent-tests")]
#[repr(C)]
pub struct Transition {
    pub about: About,
    pub uuid: [u8; 16],
    /// The number of the alert, which no other one of this kind has.
    pub alert: u32,
    /// 1 for the first transition of the alert.
    pub number: u32,
    pub time_ms: i64,
    pub from: Level,
    pub to: Level,
    /// NaN when there is none.
    pub value: f64,
    /// The one at the change before, or NaN.
    pub old_value: f64,
    /// For how long the alert had the old level, 0 when it is new.
    pub duration_ms: i64,
    /// For how long it has been raised, or was.
    pub raised_for_ms: i64,
}

/// What a connection to the database is for.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum DbMode {
    /// Only to read, beside the one that writes.
    Read,
    Write,
    /// To write, also when there is no file yet.
    Create,
    /// Not `alerts.db`, but the database of the Agent with the tables of the alerts of `health.d`. All threads share it, so there
    /// MUST NOT be a transaction.
    Agent,
}

/// How something with the database `alerts.db` ended.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(dead_code, reason = "C makes these values")]
pub enum DbResult {
    Done,
    /// There is no such file.
    Missing,
    /// The content is broken, and no repetition helps.
    Damaged,
    /// It may work later, for example when the disk has space again.
    Failed,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum CellKind {
    /// Also NULL, which is 0.
    Number,
    Text,
    Bytes,
    /// Only for a statement. NaN is NULL.
    Real,
}

/// A value of the database.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Cell {
    pub kind: CellKind,
    /// The text or the bytes.
    pub text: Bytes,
    pub number: i64,
    pub real: f64,
}

/// How many cells a row of an answer has. Those that the statement does not have are NULL.
pub const MOST_COLUMNS: usize = 16;

/// Gets each row of an answer, until it returns false. The cells are valid for the call.
pub type RowVisitor = unsafe extern "C" fn(context: *mut c_void, row: *const Cell) -> bool;

/// Where an alert comes from, for the dynamic configuration.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Listing {
    /// Not an alert, but the place where they are, and where a new one can be added.
    All,
    /// A file of the package.
    Stock,
    /// A file of the user.
    User,
    /// A file, but a person changed the alert on the dashboard.
    Dashboard,
}

/// What a person wants of an alert on the dashboard, see `netdata_alerts_configure`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
#[expect(dead_code, reason = "C makes these values")]
pub enum Command {
    /// Answers with the JSON of the form.
    Schema,
    /// Answers with the JSON of the values.
    Get,
    /// Takes the values.
    Change,
    /// The same, but nobody is there who could correct them: they were stored earlier.
    Restore,
    /// Back to the file. An alert that is in no file is gone.
    Remove,
    Enable,
    Disable,
    /// Whether the alert is on, as the answer to a change says it.
    State,
    /// Answers with the YAML of the values, for a file.
    ToFile,
}

unsafe extern "C" {
    /// Tells the dynamic configuration of an alert, and `source`, the place of the rule. `id` is the last part of its id there.
    pub fn nd_alerts_list(id: Bytes, source: Bytes, listing: Listing);

    /// Whether the dynamic configuration has the alert. It forgets one that a person removes only after that is answered.
    pub fn nd_alerts_is_listed(id: Bytes) -> bool;

    /// The alert is in no file any more.
    pub fn nd_alerts_unlist(id: Bytes);

    /// Writes what is wrong in the rules to the trace of a test.
    #[cfg(feature = "agent-tests")]
    pub fn nd_alerts_trace_problem(text: Bytes);

    /// Writes a change to the trace of a test. `because` says why, unless that is the value.
    #[cfg(feature = "agent-tests")]
    pub fn nd_alerts_trace_transition(transition: *const Transition, because: Bytes);

    /// Writes the command of a message to the trace of a test.
    #[cfg(feature = "agent-tests")]
    pub fn nd_alerts_trace_message(command: Bytes);

    /// Whether the clock is that of a test, which stands still while a script runs.
    #[cfg(feature = "agent-tests")]
    pub fn nd_alerts_has_test_clock() -> bool;

    /// Opens `alerts.db`. When that is done, `db` is a connection for one thread at a time, else it is null.
    pub fn nd_alerts_db_open(mode: DbMode, db: *mut *mut c_void) -> DbResult;

    /// Runs one statement for each of the `rows` groups of `columns` cells, or once without any.
    pub fn nd_alerts_db_run(
        db: *mut c_void,
        sql: Bytes,
        cells: *const Cell,
        columns: usize,
        rows: usize,
        visit: RowVisitor,
        context: *mut c_void,
    ) -> DbResult;

    /// Takes back what is not committed.
    pub fn nd_alerts_db_close(db: *mut c_void);

    /// Gives the file another name, so that the next open makes a new one.
    pub fn nd_alerts_db_set_aside();
}

/// Reads the rule files, at the start and whenever they changed. The rules go on with their alerts, at the start with those in the
/// database. Calls the visitor once with all that is wrong, a line for each problem.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_load(
    options: *const Options,
    settings: *const Settings,
    write: TextVisitor,
    context: *mut c_void,
) {
    others::set(&Log);
    // SAFETY: the caller follows the rules above.
    let problems = unsafe { entry::load(&*options, *settings) };
    // SAFETY: as above.
    unsafe { write(context, Bytes::of(problems.join("\n").as_bytes())) };
}

/// Evaluates the rules that are due. Returns the time at which the next one is, or the largest value when there is none.
///
/// The first node is the Agent's own. `stop` is set by another thread to end the run; what it found is then not used.
///
/// # Safety
/// - The arguments must follow the rules of this file.
/// - The hosts and the storage engine are initialised, and neither is torn down before the call returns.
/// - The caller may wait for the lock of the hosts and for SQLite.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_run(
    time_ms: i64,
    nodes: *const Node,
    count: usize,
    stop: *const bool,
) -> i64 {
    // SAFETY: the caller follows the rules above.
    unsafe { entry::run(time_ms, std::slice::from_raw_parts(nodes, count), stop) }
}

/// Does what a person wants of an alert, by the last part of its id in the dynamic configuration. Returns a status of that, and
/// gives `write` the answer: what the command says, or a message. `id`: empty for the schema of a new alert. `json`: the values,
/// for the commands that need some. A change is used from the next run, which should come soon.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_configure(
    command: Command,
    id: Bytes,
    json: Bytes,
    write: TextVisitor,
    context: *mut c_void,
) -> u16 {
    // SAFETY: the caller follows the rules above.
    let (id, json) = unsafe { (string(id), string(json)) };
    let change = |is_new| config::Command::Change {
        json: &json,
        is_new,
    };
    let command = match command {
        Command::Schema => config::Command::Schema,
        Command::Get => config::Command::Get,
        Command::Change => change(true),
        Command::Restore => change(false),
        Command::Remove => config::Command::Remove,
        Command::Enable => config::Command::Enable,
        Command::Disable => config::Command::Disable,
        Command::State => config::Command::State,
        Command::ToFile => config::Command::ToFile(&json),
    };
    let (status, answer) = entry::configure(&id, &command);
    // SAFETY: as above.
    unsafe { write(context, Bytes::of(answer.as_bytes())) };
    status
}

/// Tells what a change of an alert would have done in the last days. As `netdata_alerts_configure`, but nothing is changed. Can take
/// some seconds.
///
/// # Safety
/// As for `netdata_alerts_run`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_try(
    id: Bytes,
    json: Bytes,
    time_ms: i64,
    nodes: *const Node,
    count: usize,
    stop: *const bool,
    settings: *const Settings,
    write: TextVisitor,
    context: *mut c_void,
) -> u16 {
    // SAFETY: the caller follows the rules above.
    let (status, answer) = unsafe {
        let nodes = std::slice::from_raw_parts(nodes, count);
        entry::try_out(&string(id), &string(json), time_ms, nodes, stop, *settings)
    };
    // SAFETY: as above.
    unsafe { write(context, Bytes::of(answer.as_bytes())) };
    status
}

/// The rules did not run for some time, because the computer slept. That time does not count for them.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_alerts_after_outage(time_ms: i64) {
    entry::after_outage(time_ms);
}

/// The answer to `/api/v1/rules` or `/api/v1/alerts`, as Prometheus gives it: the HTTP status, and to `write` the JSON.
/// `node`: empty for the alerts of all nodes. `query`: the parameters as in the URL.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_respond(
    wants_rules: bool,
    node: Bytes,
    query: Bytes,
    write: TextVisitor,
    context: *mut c_void,
) -> u16 {
    let endpoint = match wants_rules {
        true => Endpoint::Rules,
        false => Endpoint::Alerts,
    };
    // SAFETY: the caller follows the rules above.
    let (node, query) = unsafe { (string(node), string(query)) };
    let node = (!node.is_empty()).then_some(&*node);
    let (status, body) = readers::respond(&endpoint, node, &query);
    // SAFETY: as above.
    unsafe { write(context, Bytes::of(body.as_bytes())) };
    status
}

/// Stores and frees everything, at the end of the Agent.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_alerts_stop(time_ms: i64) {
    entry::stop(time_ms);
}
