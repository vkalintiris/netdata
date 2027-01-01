// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of the machine GUID, all reached through their open directory.

use std::fs::{self, File, FileTimes, Metadata};
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::Path;
use std::time::SystemTime;

use nix::errno::Errno;
use nix::fcntl::{OFlag, openat, renameat};
use nix::sys::stat::Mode;
use nix::unistd::{UnlinkatFlags, fsync, unlinkat};

const CREATE_TRIES: u32 = 100;

pub(crate) fn modified_us(metadata: &Metadata) -> u64 {
    (metadata.mtime() as u64)
        .wrapping_mul(1_000_000)
        .wrapping_add(metadata.mtime_nsec() as u64 / 1000)
}

/// Opens the directory of the GUID, or makes it.
pub(crate) fn open_directory(directory: &Path, user: Option<u32>) -> io::Result<OwnedFd> {
    if let Err(e) = fs::DirBuilder::new().mode(0o775).create(directory)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    nd_files::open_own_dir(directory, user)
}

pub(crate) fn open_lock(directory: &OwnedFd, name: &str) -> io::Result<File> {
    let flags =
        OFlag::O_RDWR | OFlag::O_CREAT | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
    let mode = Mode::from_bits_truncate(0o600);
    let mut tries = 0;
    loop {
        match openat(directory, name, flags, mode) {
            // macOS says so when somebody else makes the file at the same moment
            Err(Errno::ENOENT) if tries < CREATE_TRIES => tries += 1,
            opened => return Ok(File::from(opened?)),
        }
    }
}

/// Writes `temporary` and gives it the name `name`.
pub(crate) fn save(
    directory: &OwnedFd,
    temporary: &str,
    name: &str,
    text: &str,
    at: SystemTime,
) -> io::Result<()> {
    // read-only for everyone, less the umask
    let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC;
    let mode = Mode::from_bits_truncate(0o444);
    let mut file = File::from(openat(directory, temporary, flags, mode)?);

    let published = (|| {
        file.write_all(text.as_bytes())?;
        if let Err(e) = file.set_times(FileTimes::new().set_accessed(at).set_modified(at)) {
            tracing::error!("MACHINE_GUID: cannot update the timestamps of '{temporary}': {e}");
        }
        file.sync_all()?;
        renameat(directory, temporary, directory, name)?;
        fsync(directory)?;
        Ok(())
    })();

    if published.is_err()
        && let Err(e) = unlinkat(directory, temporary, UnlinkatFlags::NoRemoveDir)
        && e != Errno::ENOENT
    {
        tracing::error!("MACHINE_GUID: cannot remove the temporary GUID file '{temporary}': {e}");
    }
    published
}
