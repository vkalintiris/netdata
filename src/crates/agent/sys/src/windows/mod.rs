// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows, from 10 and Server 2016 on.
//!
//! The modules with the names of those in `unix` (`clock`, `limits`, `machine`, `malloc`, `process`, `sched`, `sockets`,
//! `storage`) and `hardware` answer what the top of the crate asks of every system. What only Windows has is public here:
//!
//! | Question | Here | In other terms |
//! |---|---|---|
//! | settings of the machine | [`registry`], [`host_name`], [`services_file`] | files below `/etc` |
//! | counters of the system and its parts | [`perf_data`], [`perf_names`], else [`PdhCounters`] | `/proc`, `/sys` |
//! | all processes, or one of them | [`ProcessList`], [`command_line`], [`process_path`], [`process_user`] | `/proc/PID` |
//! | services | [`services`] | the units of systemd |
//! | users and groups | [`Sid`], [`account_of`] | uid and gid, `/etc/passwd` |
//! | who may use a file or a pipe | [`make_private`], [`create_private_directory`], [`with_private_access`] | `chmod 600` |
//! | disks, volumes, file systems | [`disks`](disks()), [`volumes`](volumes()), [`volume_space`], [`file_system`] | `/sys/block`, `mount`, `statvfs` |
//! | network adapters and addresses | [`network_adapters`] | `ip address` |
//! | batteries, sensors, printers | [`batteries`], [`SensorManager`], [`printers`] | `/sys/class`, CUPS |
//! | where the agent is installed | [`install_root`] | the prefix of the build |
//!
//! ```no_run
//! use nd_sys::windows::{registry, services, ServiceState};
//!
//! let build = registry::text(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuild")?;
//! let running = services()?.into_iter().filter(|service| service.state == ServiceState::Running);
//! println!("build {build} runs {} services", running.count());
//! # std::io::Result::Ok(())
//! ```
//!
//! **To add a call** look at `registry` or `services`. It needs the feature of `windows-sys` in `Cargo.toml`, a `pub use` here
//! and a line in the table above; its tests run only on Windows. Mind what differs from Unix:
//! - texts are UTF-16 that ends in zero ([`text::wide`], `text::wide_path`), and a size is in bytes for some calls and in
//!   characters for others;
//! - most calls return 0 when they fail, and tell the reason only to who asks next ([`check`]); others return the reason;
//! - what a call needs as room can grow before the next call: ask in a loop that ends;
//! - a handle goes into an `OwnedHandle`, or into a type of its own when something else than `CloseHandle` closes it;
//! - calls about shares, printers, disks, drivers and accounts of a domain can hang: say so, the caller needs a thread;
//! - a program that is linked to a function which an old Windows lacks does not start there at all: look for the oldest
//!   version in the documentation of the call, and for the library that has it there.

mod accounts;
mod adapters;
mod battery;
pub(crate) mod clock;
mod devices;
mod disks;
mod hardware;
mod install;
pub(crate) mod limits;
pub(crate) mod machine;
pub(crate) mod malloc;
mod pdh;
mod performance;
pub(crate) mod process;
mod processes;
mod programs;
pub mod registry;
pub(crate) mod sched;
mod security;
mod sensors;
mod services;
pub(crate) mod sockets;
mod spooler;
pub(crate) mod storage;
pub mod text;
mod topology;
mod volumes;

pub use accounts::{Account, account_of, enable_debug_privilege, enable_security_privilege};
pub use adapters::{Adapter, network_adapters};
pub use battery::{Battery, BatteryStatus, batteries};
pub use disks::{Disk, disks};
pub use hardware::Hardware;
pub use install::{INSTALL_ROOT_VARIABLE, install_root};
pub use machine::{
    boot_id, check_host_prefix, commit, cpus, cpuset, host_name, machine_id, memory,
    memory_in_reach, physical_memory, services_file, since_boot, windows_directory,
};
pub use pdh::{PdhCounters, PdhRows};
pub use performance::{perf_data, perf_names};
#[cfg(test)]
pub(crate) use process::name_for_test;
pub use process::{
    anonymous_memory, is_single_threaded, memory_of_process, name_of_thread, open_files,
    peak_memory, thread_id, thread_name, thread_stack_size, threads,
};

pub use crate::sid::Sid;
pub use processes::{Process, ProcessList, command_line, process_user, processes};
pub use programs::{file_description, process_path};
pub use security::{create_private_directory, make_private, with_private_access};
pub use sensors::{Report, Sensor, SensorManager, SensorValue};
pub use services::{Service, ServiceState, services};
pub use spooler::{PrintJob, Printer, printers};
pub use storage::is_held;
pub use topology::{NumaNode, ProcessorTopology, processor_topology};
pub use volumes::{
    DriveKind, FileSystem, Space, Volumes, device_of_volume, drive_kind, file_system,
    paths_of_volume, volume_at, volume_length, volume_space, volumes,
};

/// The system in the information about the build.
pub const BUILT_FOR: &str = "Windows";

/// Whether systemd may run here, with `logind` and `systemctl`.
pub const HAS_SYSTEMD: bool = false;

/// Whether a call failed for this reason, one of the constants `ERROR_*`.
pub fn is(error: &std::io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code.cast_signed())
}

/// The result of a call that returns 0 when it fails, as most of Windows do. To be asked before any other call is made.
pub fn check(result: i32) -> std::io::Result<()> {
    match result {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}
