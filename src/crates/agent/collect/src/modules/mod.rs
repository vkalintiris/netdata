// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors.

mod btrfs;
mod drm;
mod edac;
mod file_nr;
mod infiniband;
mod loadavg;
mod net_dev;
mod nfs;
mod nfsd;
mod pci_aer;
mod power_supply;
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
    infiniband::MODULE,
    nfsd::MODULE,
    nfs::MODULE,
    zfs::MODULE,
    btrfs::MODULE,
    power_supply::MODULE,
    drm::MODULE,
];
