// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of the machine: those of a host, and the null device.

use std::fs;
use std::os::unix::fs::MetadataExt;

/// Whether the files of the host can be below a directory, or why not. There is no file system to recognize them by.
pub fn check_host_prefix(prefix: &str) -> Result<(), String> {
    match fs::metadata(prefix) {
        Err(error) => Err(format!("path '{prefix}' failed to stat(): {error}")),
        Ok(file) if !file.is_dir() => Err(format!("path '{prefix}' is not a directory")),
        Ok(_) => Ok(()),
    }
}

/// Whether a device number is that of `/dev/null`, which differs from boot to boot.
pub fn is_null_device(device: u64) -> bool {
    fs::metadata("/dev/null").is_ok_and(|null| null.rdev() == device)
}
