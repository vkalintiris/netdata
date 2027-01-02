// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors of Linux. Most read files of `/proc` and `/sys`.

mod btrfs;
pub mod cgroups;
mod conntrack;
mod diskspace;
mod diskstats;
mod drm;
mod edac;
mod entropy;
mod file_nr;
pub mod functions;
mod infiniband;
mod interfaces;
mod interrupts;
mod ip_vs;
mod ipc;
mod ksm;
mod loadavg;
mod mdstat;
mod meminfo;
mod net_dev;
mod netstat;
pub mod network_protocols;
mod nfs;
mod nfsd;
mod numa;
mod pagetypeinfo;
mod pci_aer;
mod power_supply;
mod pressure;
mod reboot_required;
#[cfg(test)]
mod tests {
    mod function_rows;
}
mod sctp;
mod shared;
mod sockstat;
mod sockstat6;
mod softirqs;
mod softnet;
mod stat;
mod synproxy;
mod tc;
mod uptime;
mod vmstat;
mod wireless;
mod zfs;
mod zram;

use nd_collect_framework::linux::mountinfo;

use super::common::{idlejitter, timex};
use crate::{ModuleDef, Options, Start};

pub use functions::register as register_functions;
pub use interfaces::{ContainerInterface, Interfaces};
pub use shared::Shared;

/// All of them, in the order in which they run.
pub const ALL: &[ModuleDef] = &[
    diskspace::MODULE,
    net_dev::MODULE,
    tc::MODULE,
    stat::MODULE,
    uptime::MODULE,
    loadavg::MODULE,
    file_nr::MODULE,
    entropy::MODULE,
    reboot_required::MODULE,
    pressure::MODULE,
    interrupts::MODULE,
    softirqs::MODULE,
    vmstat::MODULE,
    meminfo::MODULE,
    ksm::MODULE,
    zram::MODULE,
    edac::MODULE,
    pci_aer::MODULE,
    numa::MODULE,
    pagetypeinfo::MODULE,
    wireless::MODULE,
    sockstat::MODULE,
    sockstat6::MODULE,
    netstat::MODULE,
    sctp::MODULE,
    softnet::MODULE,
    ip_vs::MODULE,
    infiniband::MODULE,
    conntrack::MODULE,
    synproxy::MODULE,
    diskstats::MODULE,
    mdstat::MODULE,
    nfsd::MODULE,
    nfs::MODULE,
    zfs::MODULE,
    btrfs::MODULE,
    ipc::MODULE,
    power_supply::MODULE,
    drm::MODULE,
    timex::MODULE,
    idlejitter::MODULE,
    cgroups::MODULE,
];

/// The options of `[plugins]` that switch the modules which not every system has, in the order of C.
pub const SWITCHES: &[&str] = &["tc", "diskspace", "proc", "cgroups", "timex"];

/// The variables that a collector needs in the children of the daemon.
pub fn variables_of_children(options: &dyn Options) -> Vec<(String, String)> {
    vec![cgroups::name_timeout_variable(options)]
}

/// A module of `proc.plugin`, on the thread they share. `name` is its option in `[plugin:proc]`, below `[plugins] proc`, and
/// its section is `[plugin:proc:NAME]`. `job` is its name in the charts of the daemon about itself.
const fn proc_module(name: &'static str, job: &'static str, start: Start) -> ModuleDef {
    ModuleDef {
        name,
        job,
        plugin: "proc.plugin",
        module: name,
        master_switch: Some(("plugins", "proc")),
        switch_section: "plugin:proc",
        enabled: true,
        patience: 0,
        own_section: "",
        thread: "P[proc]",
        start,
        on_end: None,
    }
}
