// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors of macOS. They ask `sysctl()`, the Mach kernel and the registry of devices (IOKit): there is no `/proc`.
//!
//! What asks the system, with its `unsafe` code, is in `nd_sys::macos`, so that a module gets plain values.

mod disks;
mod gpu;
mod interfaces;
mod load;
mod memory;
mod mounts;
mod nvme;
mod power;
mod processor;
mod protocols;
pub mod sensors;
mod thermal_pressure;
mod uptime;

use std::sync::Arc;

use nd_functions::HostFunctions;

use super::common::{idlejitter, sampled, timex};
use crate::{ModuleDef, NetworkInterfaces, Options, Setup, Start, hw_sensors};

/// All of them, in the order in which they run.
pub const ALL: &[ModuleDef] = &[
    // processor and memory
    load::MODULE,
    memory::SWAP,
    interfaces::TOTAL_MODULE,
    uptime::MODULE,
    processor::MODULE,
    memory::PAGES,
    // protocols
    protocols::MODULE,
    // power sources
    power::MODULE,
    // mounts, disks and their hardware
    mounts::MODULE,
    disks::MODULE,
    nvme::MODULE,
    // interfaces
    interfaces::MODULE,
    // graphics and sensors
    gpu::MODULE,
    sensors::MODULE,
    thermal_pressure::MODULE,
    // what other systems have, too
    timex::MODULE,
    idlejitter::MODULE,
];

/// The options of `[plugins]` that switch the modules which not every system has.
pub const SWITCHES: &[&str] = &["macos", "timex"];

/// A module of `macos.plugin`, on the thread they share. `name` is its option in `[plugin:macos]`, below `[plugins] macos`,
/// and its section is `[plugin:macos:NAME]`. `job` is its name in the charts of the daemon about itself, `module` that in
/// its charts. One that can wait for long gets a thread of its own: change `thread` of the answer.
const fn macos_module(
    name: &'static str,
    job: &'static str,
    module: &'static str,
    start: Start,
) -> ModuleDef {
    ModuleDef {
        name,
        job,
        plugin: "macos.plugin",
        module,
        master_switch: Some(("plugins", "macos")),
        switch_section: "plugin:macos",
        enabled: true,
        patience: 0,
        own_section: "",
        thread: "P[macos]",
        start,
        on_end: None,
    }
}

/// A module of the values of `sysctl()`, as `[plugin:macos:sysctl]` has them.
const fn sysctl_module(start: Start) -> ModuleDef {
    macos_module("sysctl", "sysctl", "sysctl", start)
}

/// A module of the values of Mach. The section of its options has a shorter name than its switch.
const fn mach_module(start: Start) -> ModuleDef {
    ModuleDef {
        own_section: "plugin:macos:mach_smi",
        ..macos_module(
            "mach system management interface",
            "mach_smi",
            "mach_smi",
            start,
        )
    }
}

/// What the modules know together, and what one offers to another.
#[derive(Default)]
pub struct Shared {
    /// For the Function `network-interfaces`, which the agent in C does not have on macOS: nobody offers it here.
    pub network_interfaces: NetworkInterfaces,
    /// The rows of the Function `sensors`.
    pub sensors: hw_sensors::Rows,
    pub(crate) graphics: gpu::Graphics,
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
    sensors::register(setup, host, hostname);
}
