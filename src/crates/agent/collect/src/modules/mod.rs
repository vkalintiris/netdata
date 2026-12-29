// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors.

mod btrfs;
mod conntrack;
mod drm;
mod edac;
mod file_nr;
mod infiniband;
mod ip_vs;
mod loadavg;
mod net_dev;
mod netstat;
pub mod network_protocols;
mod nfs;
mod nfsd;
mod pci_aer;
mod power_supply;
mod sctp;
mod sockstat;
mod sockstat6;
mod softnet;
mod synproxy;
mod wireless;
mod zfs;

use crate::ModuleDef;

/// All of them, in the order in which they run.
pub const ALL: &[ModuleDef] = &[
    net_dev::MODULE,
    loadavg::MODULE,
    file_nr::MODULE,
    edac::MODULE,
    pci_aer::MODULE,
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
    nfsd::MODULE,
    nfs::MODULE,
    zfs::MODULE,
    btrfs::MODULE,
    power_supply::MODULE,
    drm::MODULE,
];
