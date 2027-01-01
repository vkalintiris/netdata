// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows, from 10 and Server 2016 on.
//!
//! Public here, and not at the top of the crate, is what only Windows has: the registry, the performance counters, services,
//! accounts, other processes and the directory of the installation. The modules with the names of those
//! in `unix` have what the Unix systems share and Windows does in its own way.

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
mod text;
mod topology;
mod volumes;

pub use accounts::{Account, account_of, enable_debug_privilege, enable_security_privilege};
pub use adapters::{Adapter, network_adapters};
pub use battery::{Battery, BatteryStatus, batteries};
pub use disks::{Disk, disks};
pub use hardware::Hardware;
pub use install::{INSTALL_ROOT_VARIABLE, install_root};
pub use machine::{
    boot_id, check_host_prefix, commit, cpus, cpuset, machine_id, memory, memory_in_reach,
    physical_memory, since_boot,
};
pub use pdh::{PdhCounters, PdhRows};
pub use performance::{perf_data, perf_names};
pub use process::{
    anonymous_memory, is_single_threaded, memory_of_process, open_files, peak_memory,
    processor_time, thread_id, thread_name, thread_stack_size, threads,
};

pub use crate::sid::Sid;
pub use processes::{Process, ProcessList, command_line, process_user, processes};
pub use programs::{file_description, process_path};
pub use security::{create_private_directory, make_private, with_private_access};
pub use sensors::{Report, Sensor, SensorManager, SensorValue};
pub use services::{Service, ServiceState, services};
pub use spooler::{PrintJob, Printer, printers};
pub use topology::{NumaNode, ProcessorTopology, processor_topology};
pub use volumes::{
    DriveKind, FileSystem, Space, Volumes, device_of_volume, drive_kind, file_system,
    paths_of_volume, volume_at, volume_space, volumes,
};

/// The system in the information about the build.
pub const BUILT_FOR: &str = "Windows";

/// Whether systemd may run here, with `logind` and `systemctl`.
pub const HAS_SYSTEMD: bool = false;

/// What most calls of Windows return: 0 is a failure.
fn check(result: i32) -> std::io::Result<()> {
    match result {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}
