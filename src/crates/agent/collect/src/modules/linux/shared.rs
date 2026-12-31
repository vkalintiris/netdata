// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;

use nd_collect_framework::function_table::Published;

use super::{Interfaces, cgroups, diskspace, diskstats};
use crate::{NetworkInterfaces, Number, Separators, read_once};

/// What the modules of the daemon know together, and what one offers to another.
#[derive(Default)]
pub struct Shared {
    /// The files of `/proc` come from lxcfs.
    pub in_lxc: bool,
    /// The label `_virtualization` of the host; empty when it has none. `/sys/devices/pci` looks at root ports by default
    /// only on `none`.
    pub virtualization: String,
    /// Network interfaces that belong to containers: written by cgroups, read by `/proc/net/dev`.
    pub interfaces: Interfaces,
    /// The cgroups of the host, as the last scan of the cgroups module found them.
    pub cgroups: cgroups::Registry,
    /// The rows of the Function `network-interfaces`: written by `/proc/net/dev`.
    pub network_interfaces: NetworkInterfaces,
    /// Bytes of the cache of ZFS that it gives back under pressure: written by its module, read by `/proc/meminfo`.
    pub zfs_shrinkable: Number,
    /// The rows of the Functions `containers-vms` and `systemd-services`: written by the cgroups module.
    pub(crate) cgroup_rows: Published<cgroups::Row>,
    /// The disks and the mount points of the Functions `block-devices` and `mount-points`.
    pub(crate) block_devices: Published<diskstats::Source>,
    pub(crate) mount_points: Published<diskspace::Source>,
}

impl Shared {
    pub(crate) fn of_this_host(virtualization: String) -> Self {
        let mounts = read_once(Path::new("/proc/self/mounts")).unwrap_or_default();
        let is_lxcfs = |line| {
            Separators::SPACE
                .first::<2>(line)
                .is_some_and(|[source, point]| source == "lxcfs" && point.starts_with("/proc"))
        };
        Self {
            in_lxc: mounts.lines().any(is_lxcfs),
            virtualization,
            ..Self::default()
        }
    }
}
