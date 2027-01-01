// SPDX-License-Identifier: GPL-3.0-or-later
//! The files: how a copy is opened, and how a signal handler writes one.

use std::ffi::{CStr, CString};
use std::fs::{self, File, OpenOptions};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, OFlag, open, renameat};
use nix::poll::{PollTimeout, poll};
use nix::sys::stat::{FileStat, Mode, SFlag, fchmod, fstat, lstat};
use nix::unistd::{fsync, ftruncate, write};

use crate::store::Locations;

/// Readable by the group, whatever the umask is.
const MODE: Mode = Mode::from_bits_truncate(0o664);

/// The last place, for a file that is written before there is another.
const RUN: &str = if cfg!(target_os = "macos") {
    "/var/run"
} else {
    "/run"
};

impl Locations {
    /// The directories where the C daemon keeps its files. `user` is the one that the daemon runs as.
    pub fn new(varlib_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>, user: u32) -> Self {
        Self {
            primary: varlib_dir.into(),
            fallbacks: vec![cache_dir.into(), "/tmp".into(), RUN.into()],
            user,
        }
    }
}

/// Opens a regular file that the daemon made. `/tmp` is for everybody, so the owner of a file there is asked.
pub(crate) fn open_copy(dir: &Path, filename: &str, user: u32) -> Option<File> {
    // O_NONBLOCK keeps a FIFO that replaced the file from blocking the open
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
        .open(dir.join(filename))
        .ok()?;
    let owner = file.metadata().ok()?.uid();
    let ours =
        [0, user].contains(&owner) || fs::metadata(dir).is_ok_and(|found| found.uid() == owner);
    ours.then_some(file)
}

/// Waits. Async-signal-safe.
pub(crate) fn pause(ms: u8) {
    // with nothing to watch it is a sleep, one that a handler may call
    let _ = poll(&mut [], PollTimeout::from(ms));
}

/// The names of a file that a signal handler replaces, made before. All that it does is async-signal-safe.
pub(crate) struct CrashFile {
    temp: CString,
    path: CString,
}

impl CrashFile {
    pub(crate) fn new(path: &Path) -> Option<Self> {
        let mut temp = path.as_os_str().to_owned();
        temp.push("-crash");
        Some(Self {
            temp: CString::new(temp.as_bytes()).ok()?,
            path: CString::new(path.as_os_str().as_bytes()).ok()?,
        })
    }

    /// Makes the file under its temporary name.
    pub(crate) fn create(&self) -> Option<NewCrashFile<'_>> {
        Some(NewCrashFile {
            fd: open_temp(&self.temp)?,
            names: self,
        })
    }
}

/// A file that is being written.
pub(crate) struct NewCrashFile<'a> {
    fd: OwnedFd,
    names: &'a CrashFile,
}

impl NewCrashFile<'_> {
    /// Whether it took all of it.
    pub(crate) fn write(&mut self, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            match write(self.fd.as_fd(), data) {
                Ok(n) if n > 0 => data = data.get(n..).unwrap_or_default(),
                Err(Errno::EINTR) => {}
                _ => return false,
            }
        }
        true
    }

    /// Syncs it and puts it in the place of the old one.
    pub(crate) fn replace(self) -> bool {
        // an unsynced file is better than none
        let _ = fchmod(&self.fd, MODE);
        let _ = fsync(self.fd.as_fd());
        let (temp, path) = (self.names.temp.as_c_str(), self.names.path.as_c_str());
        drop(self.fd);
        renameat(AT_FDCWD, temp, AT_FDCWD, path).is_ok()
    }
}

/// Opens the temporary file: a regular file left by an interrupted save is reused if it has no other name, an absent
/// one is created, and nothing else is opened, so that a FIFO cannot block the handler. Async-signal-safe.
fn open_temp(path: &CStr) -> Option<OwnedFd> {
    let regular = |s: &FileStat| {
        SFlag::from_bits_truncate(s.st_mode) & SFlag::S_IFMT == SFlag::S_IFREG && s.st_nlink == 1
    };
    let before = match lstat(path) {
        Ok(found) if regular(&found) => Some(found),
        Err(Errno::ENOENT) => None,
        _ => return None,
    };
    let mut flags = OFlag::O_WRONLY | OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW;
    if before.is_none() {
        flags |= OFlag::O_CREAT | OFlag::O_EXCL;
    }
    let fd = open(path, flags, MODE).ok()?;
    let after = fstat(&fd).ok()?;
    let replaced = before.is_some_and(|b| (b.st_dev, b.st_ino) != (after.st_dev, after.st_ino));
    if !regular(&after) || replaced {
        return None;
    }
    if before.is_some() {
        ftruncate(&fd, 0).ok()?;
    }
    Some(fd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temporary_file_with_another_name_is_not_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let (file, temp) = (dir.path().join("file"), dir.path().join("temp"));
        fs::write(&file, "keep").unwrap();
        fs::hard_link(&file, &temp).unwrap();
        let path = CString::new(temp.as_os_str().as_bytes()).unwrap();
        assert!(open_temp(&path).is_none());
        assert_eq!(fs::read_to_string(&file).unwrap(), "keep");
        // the one name that is left is reused
        fs::remove_file(&file).unwrap();
        assert!(open_temp(&path).is_some());
        assert_eq!(fs::read_to_string(&temp).unwrap(), "");
    }
}
