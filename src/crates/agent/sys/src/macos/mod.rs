// SPDX-License-Identifier: GPL-3.0-or-later
//! macOS, from release 14 on, on Apple Silicon.
//!
//! Where an answer comes from, by file:
//! - `mach` and `proc`: the kernel, about memory and processes (`task_info()`, `proc_pidinfo()`); `ffi` has what `libc` lacks;
//! - `processes` and `descriptors`: all processes, and what they have open;
//! - `sysctl`, shared with FreeBSD: numbers and texts about the machine;
//! - `protocols`: the counters of the network stack;
//! - `sockets`: the sockets of a process;
//! - `machine`, `hardware`, `statistics`, `interfaces`: memory, identity, the counters of processors and of the network;
//! - `nvme` and `power`: the health of drives, batteries and UPS;
//! - `iokit` and `cf`: the registry of devices. **No type of a framework of Apple leaves this crate**: a collector gets
//!   plain values. Frameworks may not be used in a child after a `fork` without `exec`;
//! - `smc`, `hid`, `ioreport` and `thermal`: sensors and the processor of graphics. Most of it has no documentation: `private`
//!   looks such functions up;
//! - `volfs`, `pinned` and `acl`: files as root, without `O_PATH`;
//! - `signals`, `frames` and `images`: what a crash leaves.
//!
//! An interface without documentation that is gone one day gives `None` or an error, and never a crash.

mod acl;
pub mod cf;
pub mod descriptors;
mod ffi;
mod files;
mod frames;
mod hardware;
pub mod hid;
pub mod images;
pub mod interfaces;
pub mod iokit;
pub mod ioreport;
mod mach;
mod machine;
pub mod nvme;
mod pinned;
pub mod power;
mod private;
mod proc;
mod process;
pub mod processes;
pub mod protocols;
mod sched;
mod semaphore;
mod signals;
pub mod smc;
pub mod sockets;
pub mod statistics;
mod storage;
mod syslog;
pub mod thermal;
mod user;
mod volfs;

pub use crate::unix::bsd::{
    files::{allow_all_to_connect, reopen_terminal},
    machine::{check_host_prefix, is_null_device},
    mounts,
    process::{has_rights_of_its_file, oom_score, set_oom_score},
    sysctl,
};
pub use files::{bind_in, open_descriptors, path_of};
pub use hardware::Hardware;
pub use machine::{
    boot_id, cpus, cpuset, machine_id, memory, memory_in_reach, physical_memory, since_boot,
    system_is_shutting_down, uptime_awake,
};
pub use pinned::Pinned;
pub use process::{
    anonymous_memory, is_single_threaded, memory_of_process, open_files, parent_and_is_zombie,
    peak_memory, thread_id, thread_name, thread_processor_time, thread_stack_size, threads,
};
pub use sched::{HAS_POLICIES, scheduler, set_scheduler};
pub use semaphore::{semaphore_limits, semaphores_used};
pub use signals::{harmless_signals, signal_code_name};
pub use storage::{open_uncached, space, sync_to_drive, sync_to_medium};
pub use syslog::syslog;

pub(crate) use crate::unix::bsd::process::clear_environment;
#[cfg(test)]
pub(crate) use crate::unix::bsd::process::name_for_test;
pub(crate) use files::close_range;
pub(crate) use libc::ntp_adjtime as adjtimex;
pub(crate) use process::most_open_files;
pub(crate) use signals::{fault_address, frames_below, interrupted_at};
pub(crate) use user::{groups_of, set_group, set_groups, set_user};

/// The system in the information about the build.
pub const BUILT_FOR: &str = "MacOS";

/// Whether systemd may run here, with `logind` and `systemctl`.
pub const HAS_SYSTEMD: bool = false;

/// Where a daemon makes its directory for sockets and the pid file. `/var` is a link that root made.
pub const RUN_DIRECTORIES: &[&str] = &["/var/run"];

/// A file with the name of the time zone. macOS has none: the name is in the link `/etc/localtime`, after `/zoneinfo/`.
pub const TIMEZONE_NAME: &str = "/etc/timezone";

/// Where a syslog daemon listens: `_PATH_LOG`.
pub const SYSLOG_SOCKET: &str = "/var/run/syslog";

/// The names of facilities of syslog, with their codes, that do not mean the same on all systems.
pub const SYSLOG_FACILITIES: &[(&str, u8)] = &[
    ("security", 4),
    ("netinfo", 12),
    ("remoteauth", 13),
    ("install", 14),
    ("ras", 15),
    ("launchd", 24),
];

/// Linux has these two policies, macOS does not.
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
    // the instruction `brk`: libraries of Apple end a process so
    libc::SIGTRAP,
];

/// The flag of `posix_spawn()` that closes in the child all that it is not given by an action, also what another thread opens
/// meanwhile.
pub const SPAWN_CLOSES_OTHERS: Option<libc::c_int> = Some(libc::POSIX_SPAWN_CLOEXEC_DEFAULT);

/// Those of them that a stack without room raises. Their handler needs a stack of its own.
pub const OVERFLOW_SIGNALS: &[libc::c_int] = &[libc::SIGSEGV, libc::SIGBUS];

/// Runs a test in a process of its own, where no other test runs: for what the system counts for the whole process.
#[cfg(test)]
fn alone(name: &str, test: impl FnOnce()) {
    const ALONE: &str = "ND_SYS_TEST_ALONE";
    if std::env::var_os(ALONE).is_some() {
        return test();
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env(ALONE, "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stdout);
    // a wrong name would be no test, and a success
    assert!(
        child.status.success() && said.contains("1 passed"),
        "{said}"
    );
}
