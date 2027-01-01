// SPDX-License-Identifier: GPL-3.0-or-later
//! FreeBSD, from release 14 on: mostly `sysctl()`. Base FreeBSD mounts no `/proc`, so nothing here looks there.
//!
//! `disks`, `memory`, `ipc`, `protocols` and `network` have the structures of the kernel that the collectors read,
//! `processes`, `descriptors` and `sockets` what the plugins ask about others.

pub mod descriptors;
pub mod disks;
mod files;
mod hardware;
pub mod ipc;
mod machine;
pub mod memory;
pub mod network;
mod process;
pub mod processes;
pub mod protocols;
mod semaphore;
mod signals;
pub mod sockets;
pub mod sysctl;
mod unwind;

pub use files::{
    allow_all_to_connect, bind_in, open_descriptors, open_socket_to_all, path_of, reopen_terminal,
};
pub use hardware::Hardware;
pub use machine::{
    boot_id, check_host_prefix, cpus, cpuset, is_null_device, machine_id, memory, memory_in_reach,
    physical_memory, since_boot,
};
#[cfg(test)]
pub(crate) use process::name_for_test;
pub use process::{
    anonymous_memory, has_rights_of_its_file, is_single_threaded, memory_of_process, oom_score,
    open_files, peak_memory, set_oom_score, thread_id, thread_name, thread_stack_size, threads,
};
pub use semaphore::{semaphore_limits, semaphores_used};
pub use signals::{harmless_signals, interrupted_at, is_from_kernel, signal_code_name};
pub use unwind::below_signal;

pub(crate) use files::close_range;
pub(crate) use libc::ntp_adjtime as adjtimex;
pub(crate) use process::clear_environment;

/// The system in the information about the build.
pub const BUILT_FOR: &str = "FreeBSD";

/// Whether systemd may run here, with `logind` and `systemctl`.
pub const HAS_SYSTEMD: bool = false;

/// Files that are there while the machine goes down: `shutdown` makes this one before it tells `init`. The sysctl
/// `kern.shutdown` is only a node of settings and says nothing about it.
pub(crate) const SHUTDOWN_MARKERS: &[&str] = &["/var/run/nologin"];

/// Where a daemon makes its directory for sockets and the pid file, the preferred place first.
pub const RUN_DIRECTORIES: &[&str] = &["/var/run"];

/// The file with the name of the time zone. `tzsetup` writes it, and makes `/etc/localtime` a copy of the zone.
pub const TIMEZONE_NAME: &str = "/var/db/zoneinfo";

/// Where a syslog daemon listens: `_PATH_LOG`.
pub const SYSLOG_SOCKET: &str = "/var/run/log";

/// The names of facilities of syslog, with their codes, that do not mean the same on all systems.
pub const SYSLOG_FACILITIES: &[(&str, u8)] = &[("ntp", 12), ("security", 13), ("console", 14)];

/// Linux has these two policies, FreeBSD does not.
pub const SCHED_BATCH: Option<libc::c_int> = None;
pub const SCHED_IDLE: Option<libc::c_int> = None;
