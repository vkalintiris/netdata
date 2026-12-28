// SPDX-License-Identifier: GPL-3.0-or-later
//! What the alert rules in Rust and the Agent's C code call of each other. `build.rs` makes `netdata-alerts.h` from
//! `src/interface.rs`, with all of its comments. The C side is `src/health/alert-rules.c`.
//!
//! The rules for both sides:
//! - A function that is named `netdata_alerts_*` is written in Rust and called by C, one that is named `nd_alerts_*` the other
//!   way round.
//! - There is one engine for all nodes, with one lock. Rust holds it when it calls `nd_alerts_*`, so these MUST NOT call
//!   `netdata_alerts_*`, and who calls `netdata_alerts_*` MUST NOT hold a lock of the Agent.
//! - What `health.d` needs too is asked through the crate `netdata-health`, whose border has rules of its own. The threads that show
//!   alerts come from there, and the configuration page, see `log.rs`: they do not wait for the lock.
//! - Every pointer is valid for the call that receives it and never null, unless its comment says more. A text is UTF-8 without
//!   a terminator. The pointer of `Bytes` may be null when the length is 0.
//! - `_ms` is milliseconds. A time is counted from 1970.
//! - A panic in a run, a trial, a load or the configuration page does not reach C. The rules stop then, until the files are loaded
//!   again. A panic in a function that C calls for each row or node, or in a thread that shows alerts, ends the Agent.
use crate::{entry, log::Log, prometheus::Endpoint, readers};
use netdata_health::{Bytes, SqlEnd, TextVisitor, others};
use netdata_promql::Settings;
use std::ffi::{c_char, c_void};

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
    /// That of the package.
    pub stock: Bytes,
    /// The directory for `alerts.db`.
    pub cache: Bytes,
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
}

/// Work that `stop` ends: another thread sets it.
pub type Work = unsafe extern "C" fn(context: *mut c_void, stop: *const bool);

unsafe extern "C" {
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

    /// Calls `work` once as a query, which the end of the Agent waits for. Returns false without a call when the Agent ends already.
    /// `is_run`: it is a run of the rules, on their thread.
    pub fn nd_alerts_query(is_run: bool, work: Work, context: *mut c_void) -> bool;

    /// Opens a database, which a writer makes when there is none. When that is done, `connection` is one of SQLite for one thread at a
    /// time, else it is null.
    pub fn nd_alerts_db_open(
        filename: *const c_char,
        is_reader: bool,
        connection: *mut *mut c_void,
    ) -> SqlEnd;

    /// The connection to the database of the Agent, with the tables of the alerts of `health.d`. All threads share it, so there MUST
    /// NOT be a transaction. Null when there is none.
    pub fn nd_alerts_db_of_agent() -> *mut c_void;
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

/// Evaluates the rules that are due. Their thread calls it each second.
///
/// # Safety
/// - The hosts and the storage engine are initialised, and neither is torn down before the call returns.
/// - The caller may wait for the lock of the hosts and for SQLite.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_tick() {
    // SAFETY: the caller follows the rules above.
    unsafe { entry::tick() }
}

/// As after a sleep of the computer: for some time there is no run, and it does not count.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_alerts_pause() {
    entry::pause();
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
pub extern "C" fn netdata_alerts_stop() {
    entry::stop();
}
