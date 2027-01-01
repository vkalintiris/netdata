// SPDX-License-Identifier: GPL-3.0-or-later
//! Interfaces and the shutdown of the machine.

use std::path::Path;

pub use crate::system::system_is_shutting_down;

/// The index of a network interface.
pub fn interface_index(name: &str) -> Option<u32> {
    nix::net::if_::if_nametoindex(name).ok()
}

/// Whether one of these files is there, which a system makes while it goes down.
pub(crate) fn one_exists(markers: &[&str]) -> bool {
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
