// SPDX-License-Identifier: GPL-3.0-or-later
//! How files are opened, read and made durable on Unix. `windows.rs` has the same names.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

/// Opens a file that one thread uses at a time. `direct` goes around the cache of the system; a file system that cannot do it
/// answers with `InvalidInput`. A new file is for this user only.
pub fn open(options: &OpenOptions, path: &Path, direct: bool) -> io::Result<File> {
    let mut options = options.clone();
    options.mode(0o600);
    if direct {
        nd_sys::unix::open_uncached(&options, path)
    } else {
        options.open(path)
    }
}

/// A file that many threads read at the same time.
#[derive(Debug)]
pub struct SharedFile(File);

impl SharedFile {
    /// As [`open`].
    pub fn open(options: &OpenOptions, path: &Path, direct: bool) -> io::Result<Self> {
        open(options, path, direct).map(Self)
    }

    /// For its metadata. It is read with [`Self::read_at`].
    pub fn file(&self) -> &File {
        &self.0
    }

    /// Reads once at `offset`. It can be less than asked for; zero is the end of the file.
    pub fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        nd_sys::read_at(&self.0, buffer, offset)
    }
}

/// Makes a directory that the group can use too.
pub fn create_directory(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o775).create(path)
}

/// Nothing: as the C daemon, this one leaves it to the system when the disk gets what was written.
pub fn sync(_: &File) -> io::Result<()> {
    Ok(())
}

/// Whether the agent itself has put this file into the directory, beside those of the database.
pub fn is_known(_name: &str) -> bool {
    false
}

#[cfg(test)]
pub mod testing {
    pub use nd_sys::unix::path_of;

    /// Error numbers of the system.
    pub const DISK_BROKEN: i32 = libc::EIO;
    pub const DISK_FULL: i32 = libc::ENOSPC;
}
