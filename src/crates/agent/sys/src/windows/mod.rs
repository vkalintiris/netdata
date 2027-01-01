// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows, from 10 and Server 2016 on.
//!
//! Public here, and not at the top of the crate, is what only Windows has: the registry, the performance counters, services,
//! accounts and other processes. The modules with the names of those
//! in `unix` have what the Unix systems share and Windows does in its own way.

mod accounts;
pub(crate) mod clock;
mod hardware;
pub(crate) mod limits;
pub(crate) mod machine;
pub(crate) mod malloc;
mod performance;
pub(crate) mod process;
mod processes;
pub mod registry;
pub(crate) mod sched;
mod security;
mod services;
pub(crate) mod sockets;
pub(crate) mod storage;
mod text;

pub use accounts::{Account, account_of, enable_debug_privilege, enable_security_privilege};
pub use hardware::Hardware;
pub use machine::{
    boot_id, check_host_prefix, cpus, cpuset, machine_id, memory, memory_in_reach, physical_memory,
    since_boot,
};
pub use performance::{perf_data, perf_names};
pub use process::{
    anonymous_memory, is_single_threaded, memory_of_process, open_files, peak_memory, thread_id,
    thread_name, thread_stack_size, threads,
};

pub use crate::sid::Sid;
pub use processes::{Process, command_line, process_user, processes};
pub use services::{Service, ServiceState, services};

/// The system in the information about the build.
pub const BUILT_FOR: &str = "Windows";

/// Whether systemd may run here, with `logind` and `systemctl`.
pub const HAS_SYSTEMD: bool = false;
