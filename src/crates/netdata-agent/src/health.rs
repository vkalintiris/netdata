// SPDX-License-Identifier: GPL-3.0-or-later
//! What hosts and charts keep for the alerts. Only for the crate `netdata-health`, which owns what the pointers point to.
use crate::{
    ChartRef, Host, HostEntry,
    sys::health::{self as sys, ChartChanges},
};
use std::ffi::c_void;

impl HostEntry {
    /// Whether the host can have alerts now. It can be asked also of one that [`pin`](Self::pin) refuses.
    pub fn has_alerts(&self) -> bool {
        // SAFETY: this value holds the entry.
        unsafe { sys::nd_agent_host_entry_has_alerts(self.as_ptr()) }
    }
}

impl Host {
    /// The engine of its alerts, as `netdata_health_new` gave it to C.
    pub fn health(&self) -> *const c_void {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_host_health(self.as_ptr()) }
    }
}

impl ChartRef<'_> {
    /// What changed in the chart since the last call.
    pub fn take_changes(self) -> ChartChanges {
        // SAFETY: the chart is kept.
        unsafe { sys::nd_agent_chart_take_changes(self.as_ptr()) }
    }

    /// The rules are to look at the chart again, as at a new one.
    pub fn note_new(self) {
        // SAFETY: the chart is kept.
        unsafe { sys::nd_agent_chart_note_new(self.as_ptr()) }
    }

    /// What [`set_health`](Self::set_health) got, null before.
    pub fn health(self) -> *const c_void {
        // SAFETY: the chart is kept.
        unsafe { sys::nd_agent_chart_health(self.as_ptr()) }
    }

    /// Gives the chart what those need who read its alerts.
    ///
    /// # Safety
    /// The caller holds the lock of the engine of the host, the chart has nothing yet, and `health` is valid until C gives it to
    /// `netdata_health_chart_goes`.
    pub unsafe fn set_health(self, health: *const c_void) {
        // SAFETY: the chart is kept, and the caller promises the rest.
        unsafe { sys::nd_agent_chart_set_health(self.as_ptr(), health) }
    }
}
