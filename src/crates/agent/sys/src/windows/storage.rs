// SPDX-License-Identifier: GPL-3.0-or-later
//! Files on disks: reading and writing at a place, who may read them, locks, free space.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, ERROR_USER_MAPPED_FILE,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, GetDiskFreeSpaceExW};

use super::security::Descriptor;
use super::text::wide_path;
use super::{check, is};
use crate::replace::Access;

/// Reads once at `offset`, whatever the position of the file is, and moves it: threads can share a file when all of them
/// say where. It can be less than asked for; zero is the end of the file.
pub fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    file.seek_read(buffer, offset)
}

/// Fills the buffer from `offset` on, or fails with `UnexpectedEof`. Threads can share the file as with [`read_at`].
pub fn read_exact_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buffer.is_empty() {
        match file.seek_read(buffer, offset)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            read => {
                buffer = buffer.get_mut(read..).unwrap_or_default();
                offset += read as u64;
            }
        }
    }
    Ok(())
}

/// Writes all of it from `offset` on. Threads can share the file as with [`read_at`].
pub fn write_all_at(file: &File, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, offset)? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            written => {
                bytes = bytes.get(written..).unwrap_or_default();
                offset += written as u64;
            }
        }
    }
    Ok(())
}

/// Makes a file for [`crate::NewFile`]. It fails if there is something of this name.
pub(crate) fn create_new(path: &Path, access: Access, replaced: &Path) -> io::Result<File> {
    match access {
        // what the directory says
        Access::Usual | Access::EverybodyReads => File::create_new(path),
        Access::GroupReads => private_file(path),
        Access::Kept => match Descriptor::of(replaced) {
            Ok(descriptor) => descriptor.create_file(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => File::create_new(path),
            // a secret must not become readable for all
            Err(error) => Err(error),
        },
    }
}

/// Renames a file over another. Programs that look at every new file, such as virus scanners, hold one for a moment, and then
/// Windows refuses it: it is tried again for half a second. Server 2016 refuses it while anybody has the file open, also who
/// would allow it, so there a reader of ours delays a replacement as well.
pub(crate) fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    const PAUSES_MS: [u64; 6] = [10, 20, 40, 80, 150, 200];
    let mut result = fs::rename(from, to);
    if result.as_ref().is_err_and(is_refused) && make_writable(to) {
        result = fs::rename(from, to);
    }
    for pause in PAUSES_MS {
        if !result.as_ref().is_err_and(is_refused) || to.is_dir() {
            break;
        }
        sleep(Duration::from_millis(pause));
        result = fs::rename(from, to);
    }
    result
}

/// Whether another program has the file open and shares it with nobody. Backups and virus scanners do so for a moment.
pub fn is_held(error: &io::Error) -> bool {
    is(error, ERROR_SHARING_VIOLATION) || is(error, ERROR_LOCK_VIOLATION)
}

/// Whether it can be that another program has the file open.
fn is_refused(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
        || is_held(error)
        || is(error, ERROR_USER_MAPPED_FILE)
}

/// Removes a file, also one that is marked "read-only": Windows before 1809, so Server 2016, does not remove it as it is.
pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied && make_writable(path) => {
            fs::remove_file(path)
        }
        result => result,
    }
}

/// Takes the mark "read-only" from a file, which keeps it from being replaced: the C agent leaves it on files of mode 0444.
/// `false` when it has none.
fn make_writable(path: &Path) -> bool {
    let Ok(file) = fs::symlink_metadata(path) else {
        return false;
    };
    let mut permissions = file.permissions();
    if !file.is_file() || !permissions.readonly() {
        return false;
    }
    // only Unix would let everybody write then
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions).is_ok()
}

/// Makes a file that only SYSTEM, the administrators and its owner can open, whatever the directory says. It fails with
/// `AlreadyExists` if there is something of this name.
pub fn private_file(path: &Path) -> io::Result<File> {
    Descriptor::private()?.create_file(path)
}

/// Returns when the content is on the disk.
pub fn sync_to_medium(file: &File) -> io::Result<()> {
    file.sync_all()
}

/// The same: only macOS has a cheaper way.
pub fn sync_to_drive(file: &File) -> io::Result<()> {
    file.sync_all()
}

/// Returns when the disk knows the names in the directory of `path`.
pub(crate) fn sync_directory_of(path: &Path) -> io::Result<()> {
    let directory = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let synced = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(directory.unwrap_or(Path::new(".")))
        .and_then(|directory| directory.sync_all());
    match synced {
        // some file systems cannot do it, and a user may have the right to change files but not the directory
        Err(error)
            if is(&error, ERROR_INVALID_FUNCTION)
                || matches!(
                    error.kind(),
                    io::ErrorKind::InvalidInput
                        | io::ErrorKind::PermissionDenied
                        | io::ErrorKind::Unsupported
                ) =>
        {
            Ok(())
        }
        result => result,
    }
}

/// Keeps others who take this lock away from a directory, until it is dropped. Windows locks no directories, so there is a
/// file `.lock` in it, which stays: whoever removed it could remove that of the next one.
#[derive(Debug)]
pub struct DirLock {
    file: File,
    unsupported: Option<io::Error>,
}

impl DirLock {
    /// `None` when somebody has it, in this process or in another.
    pub fn take(directory: &Path) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(".lock"))?;
        let unsupported = match file.try_lock() {
            Ok(()) => None,
            Err(TryLockError::WouldBlock) => return Ok(None),
            // some network filesystems have no locks
            Err(TryLockError::Error(error)) => Some(error),
        };
        Ok(Some(Self { file, unsupported }))
    }

    /// Why the filesystem does not lock the directory, if it does not. Then nobody is kept away.
    pub fn unsupported(&self) -> Option<&io::Error> {
        self.unsupported.as_ref()
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        // after closing alone, Windows may take its time
        let _ = self.file.unlock();
    }
}

/// The bytes that this user can still write to the disk of the directory `path`.
pub fn free_space(path: &Path) -> io::Result<u64> {
    // a share of the network needs the separator at the end
    let path = wide_path(&path.join(""))?;
    let mut free = 0;
    // SAFETY: the path ends in zero, and there is room for the number; the others are not asked for
    check(unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &raw mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    })?;
    Ok(free)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    use super::*;
    use crate::replace_file;

    /// Opens a file as a program does that lets nobody rename or delete it.
    fn hold(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .unwrap()
    }

    #[test]
    fn a_file_that_another_holds_for_a_moment_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        fs::write(&path, "old").unwrap();
        let held = hold(&path);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                sleep(Duration::from_millis(100));
                drop(held);
            });
            replace_file(&path, b"new", Access::Usual).unwrap();
        });
        assert_eq!(fs::read(&path).unwrap(), b"new");

        let held = hold(&path);
        let start = Instant::now();
        assert!(replace_file(&path, b"newer", Access::Usual).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
        drop(held);
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_read_only_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        fs::write(&path, "old").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        for name in ["file", "file.tmp"] {
            fs::write(dir.path().join("new"), "left").unwrap();
            fs::rename(dir.path().join("new"), dir.path().join(name)).unwrap();
            fs::set_permissions(dir.path().join(name), permissions.clone()).unwrap();
        }
        replace_file(&path, b"new", Access::Kept).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert!(!fs::metadata(&path).unwrap().permissions().readonly());
    }
}
