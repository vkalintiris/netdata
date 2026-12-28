// SPDX-License-Identifier: GPL-3.0-or-later
//! Netdata Cloud: `src/database/sqlite/sqlite_aclk.c`. The caller may hold locks of its own component.
use super::*;
use hosts::RRDHOST;

unsafe extern "C" {
    /// Tells Cloud after `delay` milliseconds whether the host is online, and what it is. Another thread does it. Takes the lock of
    /// that one's queue inside.
    pub fn schedule_node_state_update(host: *mut RRDHOST, delay: u64);
}
