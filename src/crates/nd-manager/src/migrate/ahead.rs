// SPDX-License-Identifier: GPL-3.0-or-later

//! What can be copied while the earlier Agent runs, so that there is no Agent only for a short time.
//!
//! A file of which this copy is not the last state would be damage that nobody notices. So the complete copy leaves a file
//! out only if its [`Stamp`] is still the same, and that must be different after any change:
//!
//! - `write()` and the like set both times of a file, and also a call that sets the first of them back sets the second.
//! - A write through a mapping sets them only when it first touches a page. Then the page is open until it is written to the
//!   disk, and later writes to it leave no trace. `fsync()` writes all pages and closes them. So the stamp is from after
//!   an `fsync()`, and each later write sets the times again.
//! - Times are as coarse as some milliseconds. So the last change must be old: a later one cannot get the same time. This
//!   also leaves out writes that began and have not ended.
//!
//! Not all file systems work like this, such as tmpfs, so it is tried on each of them first. And the files of SQLite, which
//! belong together, are never copied ahead.

use super::dir::Dir;
use std::collections::HashMap;
use std::ffi::CStr;
use std::fs::{File, Metadata};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const PROBE: &CStr = c".nd-manager-migrate.probe";
/// Longer than the times of files are coarse.
const COARSE: Duration = Duration::from_millis(30);

/// Changes with each change of a file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    file: (u64, u64),
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn of(meta: &Metadata) -> Self {
        Stamp {
            file: (meta.dev(), meta.ino()),
            size: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }

    pub fn is_of(&self, meta: &Metadata) -> bool {
        *self == Self::of(meta)
    }

    /// Not if a time is in the future, because then the clock was set back.
    fn is_older_than(&self, age: Duration) -> bool {
        let now = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
        let nanoseconds = |(s, ns): (i64, i64)| i128::from(s) * 1_000_000_000 + i128::from(ns);
        let limit = now.as_nanos() as i128 - age.as_nanos() as i128;
        nanoseconds(self.modified) < limit && nanoseconds(self.changed) < limit
    }
}

/// The files that were copied ahead, by the path of the original.
#[derive(Default)]
pub struct Known(HashMap<PathBuf, Stamp>);

impl Known {
    pub fn has(&self, path: &Path, meta: &Metadata) -> bool {
        self.0.get(path).is_some_and(|stamp| stamp.is_of(meta))
    }

    pub fn add(&mut self, path: PathBuf, stamp: Stamp) {
        self.0.insert(path, stamp);
    }

    #[cfg(test)]
    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.0.keys()
    }

    pub fn bytes(&self) -> u64 {
        self.0.values().map(|stamp| stamp.size).sum()
    }
}

/// Tells which files rest.
pub struct Ahead {
    /// How long nobody has changed them.
    rest: Duration,
    /// Whether a file system tells every change, by its device.
    telling: HashMap<u64, bool>,
}

impl Ahead {
    pub fn new(rest: Duration) -> Self {
        Ahead {
            rest: rest.max(COARSE),
            telling: HashMap::new(),
        }
    }

    /// Opens a file if it can be copied ahead.
    pub fn rests(&mut self, dir: &Dir, name: &CStr) -> io::Result<Option<(File, Stamp)>> {
        let is_part = |part: &[u8]| name.to_bytes().windows(part.len()).any(|w| w == part);
        if is_part(b".db") || is_part(b".sqlite") {
            return Ok(None);
        }
        let file = dir.read(name)?;
        let stamp = Stamp::of(&file.metadata()?);
        if !stamp.is_older_than(self.rest) {
            return Ok(None);
        }
        let device = dir.0.metadata()?.dev();
        if stamp.file.0 != device || !self.tells(dir, device) {
            return Ok(None);
        }
        file.sync_all()?;
        let is_same = stamp.is_of(&file.metadata()?);
        Ok(is_same.then_some((file, stamp)))
    }

    fn tells(&mut self, dir: &Dir, device: u64) -> bool {
        *self.telling.entry(device).or_insert_with(|| {
            let tells = tells_changes(dir);
            let _ = dir.remove(PROBE);
            if !matches!(tells, Ok(true)) {
                crate::say!("Here a file system does not tell whether a mapped file was changed, so nothing on it is copied while the earlier Agent runs");
            }
            tells.unwrap_or(false)
        })
    }
}

/// Whether a write through a mapping changes the times of a file, also if it is not the first one.
fn tells_changes(dir: &Dir) -> io::Result<bool> {
    const SIZE: usize = 4096;
    let mut file = dir.create(PROBE)?;
    file.write_all(&[0; SIZE])?;
    // SAFETY: the file has the size, and the mapping is only used until it is gone. Nobody else can open the file.
    unsafe {
        let access = libc::PROT_READ | libc::PROT_WRITE;
        let none = std::ptr::null_mut();
        let map = libc::mmap(none, SIZE, access, libc::MAP_SHARED, file.as_raw_fd(), 0);
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let told = (|| {
            let mut tells = true;
            for value in 1..=3_u8 {
                let before = Stamp::of(&file.metadata()?);
                std::thread::sleep(COARSE);
                map.cast::<u8>().write_volatile(value);
                let after = Stamp::of(&file.metadata()?);
                tells &= before.modified != after.modified && before.changed != after.changed;
                file.sync_all()?;
            }
            Ok(tells)
        })();
        libc::munmap(map, SIZE);
        told
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It has no disk where it could write a page to, so no page is ever closed.
    #[test]
    fn a_file_system_in_memory_does_not_tell() {
        let path = PathBuf::from(format!("/dev/shm/nd-manager-ahead-{}", std::process::id()));
        if std::fs::create_dir(&path).is_err() {
            eprintln!("Not tested: there is no /dev/shm");
            return;
        }
        let dir = Dir(File::open(&path).unwrap());
        let tells = tells_changes(&dir);
        std::fs::remove_dir_all(&path).unwrap();
        assert!(!tells.unwrap());
    }
}
