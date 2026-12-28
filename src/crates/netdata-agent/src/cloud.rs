// SPDX-License-Identifier: GPL-3.0-or-later
//! What Netdata Cloud knows of a host.
use crate::{Host, sys::cloud as sys};

impl Host {
    /// Tells Cloud after this many milliseconds whether the host is online, and what it is. Another thread does it.
    pub fn tell_state(&self, delay_ms: u64) {
        // SAFETY: this value holds the host.
        unsafe { sys::schedule_node_state_update(self.as_ptr(), delay_ms) }
    }
}
