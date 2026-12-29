// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Agent counts about itself, for its own charts.
use crate::sys::statistics as sys;

pub use sys::SqlCounts;

/// Adds what the calling thread did with SQLite.
pub fn count_sql(counts: &SqlCounts) {
    // SAFETY: the counts are valid for the call.
    unsafe { sys::nd_agent_count_sql(counts) }
}
