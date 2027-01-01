// SPDX-License-Identifier: GPL-3.0-or-later
//! The space of a file system, files past the cache, and what is durable.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use nix::sys::statvfs::{FsFlags, statvfs};

use crate::types::Space;

/// What the file system of `path` has room for.
// the types differ between systems
#[allow(clippy::useless_conversion)]
pub fn space(path: &Path) -> io::Result<Space> {
    let system = statvfs(path)?;
    let size = u64::from(system.fragment_size());
    Ok(Space {
        total: u64::from(system.blocks()).saturating_mul(size),
        available: u64::from(system.blocks_available()).saturating_mul(size),
        files: u64::from(system.files()),
        files_available: u64::from(system.files_available()),
        read_only: system.flags().contains(FsFlags::ST_RDONLY),
    })
}

/// Opens a file whose data does not go through the cache of the system. Places, sizes and memory have to be whole blocks. A
/// file system that cannot do it answers with `InvalidInput`.
pub fn open_uncached(options: &OpenOptions, path: &Path) -> io::Result<File> {
    options.clone().custom_flags(libc::O_DIRECT).open(path)
}

/// Returns when the content is on the disk.
pub fn sync_to_medium(file: &File) -> io::Result<()> {
    file.sync_all()
}

/// The same: only macOS has a cheaper way.
pub fn sync_to_drive(file: &File) -> io::Result<()> {
    file.sync_all()
}
