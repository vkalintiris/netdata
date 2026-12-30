// SPDX-License-Identifier: GPL-3.0-or-later
//! Which metrics have stored samples or may get some.
use crate::sys::retention as sys;

/// Says of each metric whether the storage engine has no samples of it, and no dimension in memory waits for its first one. All are
/// `false` when it cannot tell. The answer is of one moment.
///
/// It needs no [`Agent`](crate::Agent), because it is asked while a file of the Agent is written. The storage engine MUST have been
/// started, and the thread MUST NOT hold a lock of it.
pub fn are_empty(metrics: &[[u8; 16]]) -> Vec<bool> {
    let mut are_empty = vec![false; metrics.len()];
    // SAFETY: both have as many places as `metrics`.
    unsafe {
        sys::nd_agent_metrics_are_empty(metrics.as_ptr(), metrics.len(), are_empty.as_mut_ptr());
    }
    are_empty
}
