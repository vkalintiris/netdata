// SPDX-License-Identifier: GPL-3.0-or-later
//! Free space.

use std::io;
use std::path::Path;

/// The bytes that this user can still write to the file system of `path`.
pub fn free_space(path: &Path) -> io::Result<u64> {
    // not `statvfs()`, which counts blocks in 32 bits
    let system = nix::sys::statfs::statfs(path)?;
    let size = u64::from(system.block_size());
    Ok(system.blocks_available().saturating_mul(size))
}
