// SPDX-License-Identifier: GPL-3.0-or-later
//! Interfaces and the shutdown of the machine.

use std::path::Path;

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

    #[test]
    fn the_null_device_is_told_from_others() {
        use std::os::unix::fs::MetadataExt;
        let device = |path: &str| std::fs::metadata(path).unwrap().rdev();
        assert!(is_null_device(device("/dev/null")));
        assert!(!is_null_device(device("/dev/zero")));
    }
}
