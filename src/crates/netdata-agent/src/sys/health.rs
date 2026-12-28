// SPDX-License-Identifier: GPL-3.0-or-later
//! What hosts and charts keep for the alerts: `src/health/health-fields-rust.c`.
//!
//! The crate `netdata-health` owns what the pointers point to. The caller of the functions here may hold the lock of an alert
//! engine.
use super::*;
use charts::RRDSET;
use hosts::{RRDHOST, RRDHOST_ACQUIRED};

/// Why the rules are to look at a chart again.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChartChanges {
    /// It is new, or changed in some way.
    pub is_new: bool,
    /// Its labels or its name changed: its alerts are made anew.
    pub is_relabeled: bool,
}

unsafe extern "C" {
    /// What `nd_agent_host_set_health` got, null before. The host is pinned, or its caller keeps it. Takes no lock.
    pub fn nd_agent_host_health(host: *const RRDHOST) -> *const c_void;

    /// The host keeps this for the crate `netdata-health`. It gets it before others can see it, and null when nobody can see it any
    /// more. Takes no lock.
    pub fn nd_agent_host_set_health(host: *mut RRDHOST, health: *const c_void);

    /// Whether the host of an entry can have alerts: it is in the index, it is not archived, and `netdata_health_is_in_use` is
    /// true for it. The host needs no pin.
    ///
    /// Waits for `rrd_rdlock()`, but not for a removal of the host. Calls Rust with that lock held:
    /// `netdata_health_is_in_use`, which waits for nobody.
    pub fn nd_agent_host_entry_has_alerts(entry: *const RRDHOST_ACQUIRED) -> bool;

    /// What changed in a chart since the last call. Takes no lock.
    pub fn nd_agent_chart_take_changes(chart: *mut RRDSET) -> ChartChanges;

    /// The rules are to look at the chart again, as at a new one. Calls Rust with no lock held:
    /// `netdata_health_chart_changed`, which waits for nobody.
    pub fn nd_agent_chart_note_new(chart: *mut RRDSET);

    /// What `nd_agent_chart_set_health` got, null before. Takes no lock.
    pub fn nd_agent_chart_health(chart: *mut RRDSET) -> *const c_void;

    /// The chart keeps this for those who read its alerts.
    ///
    /// The caller holds the lock of the engine of the host and the chart has nothing yet, or nobody else uses the chart any more and it
    /// gets null. Takes no lock.
    pub fn nd_agent_chart_set_health(chart: *mut RRDSET, health: *const c_void);
}
