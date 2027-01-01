// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

use nix::sys::resource::{UsageWho, getrusage};
use nix::sys::time::{TimeVal, TimeValLike as _};

use crate::cpu::CpuTime;

/// The database of the names of services.
pub(crate) fn services_file() -> std::path::PathBuf {
    "/etc/services".into()
}

/// The processor time of this thread.
pub(crate) fn thread_time() -> CpuTime {
    let microseconds = |time: TimeVal| time.num_microseconds().unsigned_abs();
    getrusage(UsageWho::RUSAGE_THREAD).map_or(CpuTime::default(), |usage| CpuTime {
        user: microseconds(usage.user_time()),
        system: microseconds(usage.system_time()),
    })
}
