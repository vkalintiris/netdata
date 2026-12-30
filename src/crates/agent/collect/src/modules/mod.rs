// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors.

mod btrfs;
pub mod cgroups;
mod conntrack;
pub(crate) mod diskspace;
pub(crate) mod diskstats;
mod drm;
mod edac;
mod entropy;
mod file_nr;
mod idlejitter;
mod infiniband;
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
mod sctp;
mod sockstat;
mod sockstat6;
mod softirqs;
mod softnet;
mod stat;
mod synproxy;
mod tc;
mod timex;
mod uptime;
mod vmstat;
mod wireless;
mod zfs;
mod zram;

use crate::ModuleDef;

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
