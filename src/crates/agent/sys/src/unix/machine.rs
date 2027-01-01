// SPDX-License-Identifier: GPL-3.0-or-later
//! The types of what is asked about the machine.

use std::path::Path;

/// In bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    /// What programs can get without swapping.
    pub available: u64,
}

/// A value that the firmware tells about the machine (SMBIOS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareValue {
    SystemVendor,
    SystemUuid,
    ProductName,
    ProductVersion,
    ProductSku,
    ProductFamily,
    BoardName,
    BoardVersion,
    BoardVendor,
    ChassisType,
    ChassisVendor,
    ChassisVersion,
    BiosDate,
    BiosRelease,
    BiosVersion,
    BiosVendor,
}

/// The index of a network interface.
pub fn interface_index(name: &str) -> Option<u32> {
    nix::net::if_::if_nametoindex(name).ok()
}

/// Whether the machine goes down. It reads the filesystem.
pub fn system_is_shutting_down() -> bool {
    let markers = crate::system::SHUTDOWN_MARKERS;
    markers.iter().any(|marker| Path::new(marker).exists())
}

#[cfg(test)]
mod tests {
    use crate::unix::is_null_device;
    use crate::*;

    #[test]
    fn the_machine_is_known() {
        let memory = memory().unwrap();
        assert!(memory.total > 0 && memory.available <= memory.total);
        assert!(memory_in_reach().is_some_and(|m| m.total <= memory.total));
        assert!(physical_memory() > 0);
        assert!(cpus().is_some_and(|cpus| cpus > 0));
        assert!(!since_boot().is_zero());
        assert_eq!(interface_index("no such interface"), None);
        // what a container has of these is not known: they are asked for without a failure
        let _ = (boot_id(), machine_id().count());
    }

    #[test]
    fn the_null_device_is_told_from_others() {
        use std::os::unix::fs::MetadataExt;
        let device = |path: &str| std::fs::metadata(path).unwrap().rdev();
        assert!(is_null_device(device("/dev/null")));
        assert!(!is_null_device(device("/dev/zero")));
    }
}
