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
mod unwind;

pub use crate::unix::bsd::{
    files::{allow_all_to_connect, reopen_terminal},
    machine::{check_host_prefix, is_null_device},
    process::{has_rights_of_its_file, oom_score, set_oom_score},
    sysctl,
};
pub use crate::unix::not_apple::{
    pinned::Pinned,
    policy::{HAS_POLICIES, scheduler, set_scheduler},
    process::thread_processor_time,
    storage::{open_uncached, space, sync_to_drive, sync_to_medium},
};
pub use files::{bind_in, open_descriptors, path_of};
pub use hardware::Hardware;
pub use machine::{
    boot_id, cpus, cpuset, machine_id, memory, memory_in_reach, physical_memory, since_boot,
    system_is_shutting_down, uptime_awake,
};
pub use process::{
    anonymous_memory, is_single_threaded, memory_of_process, open_files, peak_memory, thread_id,
    thread_name, thread_stack_size, threads,
};
pub use semaphore::{semaphore_limits, semaphores_used};
pub use signals::{harmless_signals, signal_code_name};

#[cfg(test)]
pub(crate) use crate::unix::bsd::process::name_for_test;
pub(crate) use crate::unix::{
    bsd::process::clear_environment,
    not_apple::{
        interrupted::{fault_address, frames_below},
        user::{groups_of, set_group, set_groups, set_user},
    },
};
pub(crate) use files::{close_range, open_socket_to_all};
pub(crate) use libc::ntp_adjtime as adjtimex;
pub(crate) use process::most_open_files;
pub(crate) use signals::{interrupted_at, is_from_kernel};
pub(crate) use unwind::below_signal;

/// The system in the information about the build.
pub const BUILT_FOR: &str = "FreeBSD";

/// Whether systemd may run here, with `logind` and `systemctl`.
pub const HAS_SYSTEMD: bool = false;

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

/// Signals that end the process because of what it did, or ran out of: the daemon leaves a record when it dies of one.
pub const DEADLY_SIGNALS: &[libc::c_int] = &[
    libc::SIGBUS,
    libc::SIGSEGV,
    libc::SIGFPE,
    libc::SIGILL,
    libc::SIGABRT,
    libc::SIGSYS,
    libc::SIGXCPU,
    libc::SIGXFSZ,
];

/// The flag of `posix_spawn()` that closes in the child all that it is not given. Only macOS has one.
pub const SPAWN_CLOSES_OTHERS: Option<libc::c_int> = None;

/// Those of them that a stack without room raises. Their handler needs a stack of its own.
pub const OVERFLOW_SIGNALS: &[libc::c_int] = &[libc::SIGSEGV];
