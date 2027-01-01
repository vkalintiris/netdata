// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.

use std::path::PathBuf;

use crate::cpu::CpuTime;

/// The database of the names of services.
pub(crate) fn services_file() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join(r"System32\drivers\etc\services")
}

/// The processor time of this thread. Windows counts it in steps of its clock, about 16 ms.
pub(crate) fn thread_time() -> CpuTime {
    nd_sys::windows::thread_processor_time()
        .map_or_else(CpuTime::default, |(user, system)| CpuTime { user, system })
}
