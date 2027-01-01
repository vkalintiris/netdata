// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of the machine GUID. Who may use them is what the directory of the state says.

use std::fs::{self, File, FileTimes, Metadata, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nd_files::Links;
use nd_sys::{Access, NewFile};

pub(crate) fn modified_us(metadata: &Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .and_then(|since| u64::try_from(since.as_micros()).ok())
        .unwrap_or(0)
}

pub(crate) fn open_directory(directory: &Path, _user: Option<u32>) -> io::Result<PathBuf> {
    match fs::create_dir(directory) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ if !directory.is_dir() => Err(io::ErrorKind::NotADirectory.into()),
        _ => Ok(directory.to_owned()),
    }
}

pub(crate) fn open_lock(directory: &Path, name: &str) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    nd_files::open_regular(&directory.join(name), &options, Links::Refused)
}

/// Writes `temporary` and gives it the name `name`.
pub(crate) fn save(
    directory: &Path,
    temporary: &str,
    name: &str,
    text: &str,
    at: SystemTime,
) -> io::Result<()> {
    let mut new = NewFile::create(
        directory.join(temporary),
        directory.join(name),
        Access::Usual,
    )?;
    new.write_all(text.as_bytes())?;
    let times = FileTimes::new().set_accessed(at).set_modified(at);
    if let Err(e) = new.file().set_times(times) {
        tracing::error!("MACHINE_GUID: cannot update the timestamps of '{temporary}': {e}");
    }
    new.replace_synced()
}
