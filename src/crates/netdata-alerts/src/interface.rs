// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Agent's C code calls of the alert rules in Rust. `build.rs` makes `netdata-alerts.h` from
//! `src/interface.rs`, with all of its comments. The C side is `src/health/alert-rules.c`.
//!
//! The rules for both sides:
//! - A function that is named `netdata_alerts_*` is written in Rust and called by C. The other way round goes through the crates
//!   `netdata-agent` and `netdata-health`, whose borders have rules of their own.
//! - There is one engine for all nodes, with one lock. Rust holds it when it calls C, so who calls `netdata_alerts_*` MUST NOT hold a
//!   lock of the Agent.
//! - The threads that show alerts come from the crate `netdata-health`, and so does the configuration page, see `log.rs`: they do
//!   not wait for the lock.
//! - Every pointer is valid for the call that receives it and never null, unless its comment says more. A text is UTF-8 without
//!   a terminator. The pointer of `Bytes` may be null when the length is 0.
//! - `_ms` is milliseconds. A time is counted from 1970.
//! - A panic in a run, a trial, a load or the configuration page does not reach C. The rules stop then, until the files are loaded
//!   again. A panic in a function that C calls for each row or node, or in a thread that shows alerts, ends the Agent.
use crate::{entry, log::Log, prometheus::Endpoint, readers};
use netdata_agent::Bytes;
use netdata_health::{TextVisitor, others};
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
    /// That of the package.
    pub stock: Bytes,
    /// The directory for `alerts.db`.
    pub cache: Bytes,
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

/// Evaluates the rules, each second until the Agent ends. Their thread calls it, once the files are loaded. Then it stores and frees
/// everything.
///
/// # Safety
/// - The hosts and the storage engine are initialised, and neither is torn down before the call returns.
/// - The caller may wait for the lock of the hosts and for SQLite.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_run() {
    // SAFETY: the caller follows the rules above.
    unsafe { entry::go() }
}

/// One of the runs, for the player of a scenario.
///
/// # Safety
/// - The hosts and the storage engine are initialised, and neither is torn down before the call returns.
/// - The caller may wait for the lock of the hosts and for SQLite.
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn netdata_alerts_tick() {
    // SAFETY: the caller follows the rules above.
    unsafe { entry::tick() }
}

/// As after a sleep of the computer: for some time there is no run, and it does not count.
#[cfg(feature = "agent-tests")]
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
#[cfg(feature = "agent-tests")]
#[unsafe(no_mangle)]
pub extern "C" fn netdata_alerts_stop() {
    entry::stop();
}
