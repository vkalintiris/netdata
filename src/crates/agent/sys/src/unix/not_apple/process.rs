// SPDX-License-Identifier: GPL-3.0-or-later
//! The processor time of one thread.

use nix::sys::resource::UsageWho;

/// The time that the calling thread used, as [`crate::processor_time`].
pub fn thread_processor_time() -> Option<(u64, u64)> {
    crate::unix::process::time_of(UsageWho::RUSAGE_THREAD)
}
