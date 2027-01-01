// SPDX-License-Identifier: GPL-3.0-or-later
//! The space of a file system, files past the cache, and what is durable.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

use crate::types::Space;

/// What the file system of `path` has room for.
pub fn space(path: &Path) -> io::Result<Space> {
    // not `statvfs()`, which counts blocks in 32 bits
    let system = nix::sys::statfs::statfs(path)?;
    let size = u64::from(system.block_size());
    let files_available = system.files_free();
    Ok(Space {
        total: system.blocks().saturating_mul(size),
        available: system.blocks_available().saturating_mul(size),
        files: system.files(),
        files_available,
        read_only: system.flags().contains(nix::mount::MntFlags::MNT_RDONLY),
    })
}

/// Opens a file whose data does not stay in the cache of the system. Any place and size can be read and written.
pub fn open_uncached(options: &OpenOptions, path: &Path) -> io::Result<File> {
    let file = options.open(path)?;
    // it only saves memory: where it cannot be had, the file works as well
    // SAFETY: it changes a flag of a descriptor that is open, and nothing else
    unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) };
    Ok(file)
}

/// Returns when the content is on the medium, and not only in the cache of the drive, where a loss of power finds it. This
/// takes some milliseconds: for what is written rarely and must not be lost.
pub fn sync_to_medium(file: &File) -> io::Result<()> {
    // `sync_all()` asks for it with F_FULLFSYNC, which network file systems do not have
    file.sync_all().or_else(|_| sync_to_drive(file))
}

/// Returns when the drive has the content: a crash of the system does not harm it, a loss of power can.
pub fn sync_to_drive(file: &File) -> io::Result<()> {
    Ok(nix::unistd::fsync(file)?)
}
