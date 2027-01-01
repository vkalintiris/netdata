// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux: mostly files of `/proc` and `/sys`.

mod files;
mod hardware;
mod machine;
mod memory;
mod process;
mod semaphore;
mod signals;

pub use files::{
    allow_all_to_connect, bind_in, open_descriptors, open_socket_to_all, path_of, reopen_terminal,
};
pub use hardware::{Hardware, HardwarePaths};
pub use machine::{
    boot_id, check_host_prefix, cpus, cpuset, is_null_device, machine_id, physical_memory,
    since_boot,
};
pub use memory::{memory, memory_in_reach};
#[cfg(test)]
pub(crate) use process::name_for_test;
pub use process::{
    anonymous_memory, has_rights_of_its_file, is_single_threaded, memory_of_process, oom_score,
    open_files, peak_memory, set_oom_score, thread_id, thread_name, thread_stack_size, threads,
};
pub use semaphore::{semaphore_limits, semaphores_used};
pub use signals::{
    below_signal, harmless_signals, interrupted_at, is_from_kernel, signal_code_name,
};

pub(crate) use files::close_range;
pub(crate) use libc::adjtimex;
pub(crate) use process::clear_environment;

/// The system in the information about the build.
pub const BUILT_FOR: &str = "Linux";

/// Whether systemd may run here, with `logind` and `systemctl`.
pub const HAS_SYSTEMD: bool = true;

/// Files that are there while the machine goes down.
pub(crate) const SHUTDOWN_MARKERS: &[&str] = &["/etc/nologin", "/etc/halt", "/run/nologin"];

/// Where a daemon makes its directory for sockets and the pid file, the preferred place first.
pub const RUN_DIRECTORIES: &[&str] = &["/run", "/var/run"];

/// The file with the name of the time zone, where `/etc/localtime` is no link to the zone.
pub const TIMEZONE_NAME: &str = "/etc/timezone";

/// Where a syslog daemon listens.
pub const SYSLOG_SOCKET: &str = "/dev/log";

/// The names of facilities of syslog, with their codes, that do not mean the same on all systems.
pub const SYSLOG_FACILITIES: &[(&str, u8)] = &[("security", 4)];

pub const SCHED_BATCH: Option<libc::c_int> = Some(libc::SCHED_BATCH);
pub const SCHED_IDLE: Option<libc::c_int> = Some(libc::SCHED_IDLE);
