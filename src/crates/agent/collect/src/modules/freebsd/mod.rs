// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors of FreeBSD. They ask `sysctl()` or the library of C: there is no `/proc`.
//!
//! The kernel's structures and their `unsafe` code are in `nd_sys::freebsd`, so that a module reads fields with names.

mod battery;
mod disks;
mod icmp;
mod interfaces;
mod interrupts;
mod ip;
mod ipc;
mod ipfw;
mod memory;
mod mounts;
mod processes;
mod processor;
mod tcp;
mod udp;
mod uptime;
mod zfs;

use std::sync::Arc;

use nd_functions::HostFunctions;

use super::common::{idlejitter, sampled, timex};
use crate::{ModuleDef, NetworkInterfaces, Options, Setup, Start, register_network_interfaces};

/// All of them, in the order in which they run.
pub const ALL: &[ModuleDef] = &[
    processor::CP_TIME,
    processes::LOAD,
    memory::RAM,
    memory::SWAP,
    memory::SWAP_RESERVED,
    memory::SWAP_IO,
    processes::TOTALS,
    processes::FORKS,
    processes::SYSTEM_CALLS,
    processes::CONTEXT_SWITCHES,
    interrupts::BY_SOURCE,
    interrupts::DEVICE,
    interrupts::SOFTWARE,
    interrupts::NETWORK_QUEUES,
    ipc::SEMAPHORES,
    ipc::SHARED_MEMORY,
    ipc::MESSAGE_QUEUES,
    uptime::MODULE,
    memory::PAGE_FAULTS,
    processor::CP_TIMES,
    processor::TEMPERATURE,
    processor::FREQUENCY,
    battery::MODULE,
    disks::MODULE,
    mounts::MODULE,
    tcp::STATES,
    tcp::COUNTERS,
    udp::MODULE,
    icmp::VERSION_4,
    ip::VERSION_4,
    ip::VERSION_6,
    icmp::VERSION_6,
    interfaces::MODULE,
    zfs::ARC,
    zfs::TRIM,
    ipfw::MODULE,
    timex::MODULE,
    idlejitter::MODULE,
];

/// The options of `[plugins]` that switch the modules which not every system has.
pub const SWITCHES: &[&str] = &["freebsd", "timex"];

/// A module of `freebsd.plugin`, on the thread they share. `name` is its option in `[plugin:freebsd]`, below `[plugins]
/// freebsd`, and its section is `[plugin:freebsd:NAME]`. `job` is its name in the charts of the daemon about itself.
const fn freebsd_module(name: &'static str, job: &'static str, start: Start) -> ModuleDef {
    ModuleDef {
        name,
        job,
        plugin: "freebsd.plugin",
        module: name,
        master_switch: Some(("plugins", "freebsd")),
        switch_section: "plugin:freebsd",
        enabled: true,
        patience: 0,
        own_section: "",
        thread: "P[freebsd]",
        start,
        on_end: None,
    }
}

/// What the modules know together, and what one offers to another.
#[derive(Default)]
pub struct Shared {
    /// The rows of the Function `network-interfaces`: written by the module of the interfaces.
    pub network_interfaces: NetworkInterfaces,
}

impl Shared {
    /// `virtualization` is the label `_virtualization` of the host. Nothing here depends on it.
    pub(crate) fn of_this_host(_virtualization: String) -> Self {
        Self::default()
    }
}

/// The variables that a collector needs in the children of the daemon.
pub fn variables_of_children(_: &dyn Options) -> Vec<(String, String)> {
    Vec::new()
}

/// Registers the Functions of the modules that are not switched off.
pub fn register_functions(setup: &Arc<Setup>, host: &HostFunctions, hostname: &str) {
    if interfaces::MODULE.is_on(&*setup.options) {
        register_network_interfaces(host, setup, hostname.to_owned());
    }
}
