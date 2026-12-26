// SPDX-License-Identifier: GPL-3.0-or-later
//! What the alert rules in Rust and the Agent's C code call of each other. `build.rs` makes `netdata-alerts.h` from
//! `src/interface.rs`, with all of its comments. The C side is `src/health/alert-rules.c`.
//!
//! The rules for both sides:
//! - A function that is named `netdata_alerts_*` is written in Rust and called by C, one that is named `nd_alerts_*` the other
//!   way round.
//! - There is one engine for all nodes, with one lock. Rust holds it when it calls `nd_alerts_*`, so these MUST NOT call
//!   `netdata_alerts_*`, and who calls `netdata_alerts_*` MUST NOT hold a lock of the Agent.
//! - Every pointer is valid for the call that receives it and never null, unless its comment says more. A text is UTF-8 without
//!   a terminator. The pointer of `Bytes` may be null when the length is 0.
//! - `_ms` is milliseconds. A time is counted from 1970.
//! - A panic never reaches C. The rules stop then, until the files are loaded again.
use crate::entry;
use netdata_promql::Settings;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Bytes {
    pub data: *const u8,
    pub len: usize,
}

impl Bytes {
    pub(crate) fn of(value: &str) -> Self {
        Self {
            data: value.as_ptr(),
            len: value.len(),
        }
    }

    /// # Safety
    /// The bytes must be valid.
    pub(crate) unsafe fn text(self) -> String {
        if self.len == 0 {
            return String::new();
        }
        // SAFETY: the pointer may be null only when the length is 0; the caller has the rest.
        let bytes = unsafe { std::slice::from_raw_parts(self.data, self.len) };
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Where the rule files are.
#[repr(C)]
pub struct Directories {
    pub user: Bytes,
    /// Empty when the rules of the package are not wanted.
    pub stock: Bytes,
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
}

/// What `nd_alerts_chart` found.
#[repr(C)]
#[derive(Default)]
pub struct Chart {
    /// False when there is no such chart in memory, and then the rest says nothing.
    pub exists: bool,
    pub is_obsolete: bool,
    pub every_ms: i64,
    /// When it was last collected.
    pub last_ms: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Level {
    Clear,
    Warning,
    Critical,
}

/// Why the level of an alert changed.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum Reason {
    /// The value, or for how long it was so.
    Value,
    NoData,
    /// The rule or an override is another one now, or is gone.
    RuleChanged,
    /// The rule has more alerts than its group allows.
    Limit,
    /// What it watched was taken away.
    Removed,
}

/// The level of an alert changed.
#[repr(C)]
pub struct Transition {
    /// The number of the alert, which no other one of this kind has.
    pub alert: u32,
    pub time_ms: i64,
    pub name: Bytes,
    /// The GUID of the node.
    pub node: Bytes,
    pub context: Bytes,
    /// A chart or a text that no chart has. Empty when all charts of the context on the node are meant.
    pub chart: Bytes,
    pub chart_name: Bytes,
    pub from: Level,
    pub to: Level,
    pub reason: Reason,
    /// NaN when there is none.
    pub value: f64,
    /// The one at the change before, or NaN.
    pub old_value: f64,
    /// For how long the alert had the old level, 0 when it is new.
    pub duration_ms: i64,
    pub unit: Bytes,
    pub summary: Bytes,
    pub info: Bytes,
    /// Who is told. Empty for the default.
    pub recipient: Bytes,
    pub class: Bytes,
    pub component: Bytes,
    pub r#type: Bytes,
}

unsafe extern "C" {
    /// Whether an alert of `health.d` with this name is switched on. Both would be one alert on the dashboard and in Cloud.
    pub fn nd_alerts_is_taken(name: Bytes) -> bool;

    pub fn nd_alerts_chart(node: Bytes, chart: Bytes) -> Chart;

    /// Something in the rules is wrong; a line for the log.
    pub fn nd_alerts_problem(text: Bytes);

    pub fn nd_alerts_changed(transition: *const Transition);
}

/// Reads the rule files, at the start and whenever they changed. The rules go on with their alerts. `first_number` is the number of
/// the first alert, when there was none before.
///
/// # Safety
/// The arguments must follow the rules of this file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_load(
    directories: *const Directories,
    settings: *const Settings,
    first_number: u32,
) {
    // SAFETY: the caller follows the rules above.
    unsafe {
        let Directories { user, stock } = &*directories;
        entry::load(&user.text(), &stock.text(), *settings, first_number);
    }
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

/// The rules did not run for some time, because the computer slept. That time does not count for them.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_alerts_after_outage(time_ms: i64) {
    entry::after_outage(time_ms);
}

/// Frees everything, at the end of the Agent.
#[unsafe(no_mangle)]
pub extern "C" fn netdata_alerts_forget() {
    entry::forget();
}
