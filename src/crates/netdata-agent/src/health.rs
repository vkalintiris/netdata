// SPDX-License-Identifier: GPL-3.0-or-later
//! What hosts and charts keep for the alerts. Only for the crate `netdata-health`, which owns what the pointers point to.
use crate::{
    ChartRef, Host, HostEntry,
    sys::{
        health::{self as sys, ChartChanges},
        hosts::RRDHOST,
    },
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
    /// What [`set_health`](Self::set_health) got, null before.
    pub fn health(&self) -> *const c_void {
        // SAFETY: the host is kept.
        unsafe { health_of_host(self.as_ptr()) }
    }

    /// Gives the host what the crate `netdata-health` has of it.
    ///
    /// # Safety
    /// Nobody else can see the host, yet or any more. `health` is valid until it gets null.
    pub unsafe fn set_health(&self, health: *const c_void) {
        // SAFETY: the host is kept, and the caller promises the rest.
        unsafe { sys::nd_agent_host_set_health(self.as_ptr(), health) }
    }
}

/// As [`Host::health`], for the many calls of C that ask for nothing else of the host.
///
/// # Safety
/// The host is one of the Agent, and it is not removed during the call.
pub unsafe fn health_of_host(host: *const RRDHOST) -> *const c_void {
    // SAFETY: the caller promises it.
    unsafe { sys::nd_agent_host_health(host) }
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
    /// Nobody else sets it now: the caller holds the lock of the engine of the host, or nobody else uses the chart any more. `health` is
    /// valid until the chart gets null.
    pub unsafe fn set_health(self, health: *const c_void) {
        // SAFETY: the chart is kept, and the caller promises the rest.
        unsafe { sys::nd_agent_chart_set_health(self.as_ptr(), health) }
    }
}
