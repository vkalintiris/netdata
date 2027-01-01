// SPDX-License-Identifier: GPL-3.0-or-later
//! Free space.

use std::io;
use std::path::Path;

/// The bytes that this user can still write to the file system of `path`.
pub fn free_space(path: &Path) -> io::Result<u64> {
    let system = nix::sys::statvfs::statvfs(path)?;
    // the types differ between systems
    #[allow(clippy::useless_conversion)]
    let (blocks, size) = (
        u64::from(system.blocks_available()),
        u64::from(system.fragment_size()),
    );
    Ok(blocks.saturating_mul(size))
}
