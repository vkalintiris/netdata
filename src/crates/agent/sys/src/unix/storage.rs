// SPDX-License-Identifier: GPL-3.0-or-later
//! Files on disks: reading and writing at a place, who may read them, locks, free space.

use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use crate::replace::Access;

pub use crate::system::{space, sync_to_drive, sync_to_medium};
// a file without the right to write it is removed like any other
pub(crate) use std::fs::remove_file;

/// The bytes that this user can still write to the file system of `path`.
pub fn free_space(path: &Path) -> io::Result<u64> {
    Ok(space(path)?.available)
}

/// Opens a file that others may make at the same moment, such as that of a lock. `open` is called again when macOS answers
/// that there is no such file: it does so to those who come second, although they would make it too.
pub fn open_shared<T>(mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    // the next one finds it, so a few are plenty; without the directory the answer stays
    let mut left = if cfg!(target_os = "macos") { 10 } else { 0 };
    loop {
        match open() {
            Err(error) if error.kind() == io::ErrorKind::NotFound && left > 0 => left -= 1,
            opened => return opened,
        }
    }
}

/// Reads once at `offset`, whatever the position of the file is: threads can share a file. It can be less than asked for;
/// zero is the end of the file.
pub fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    file.read_at(buffer, offset)
}

/// Fills the buffer from `offset` on, or fails with `UnexpectedEof`. Threads can share the file.
pub fn read_exact_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<()> {
    file.read_exact_at(buffer, offset)
}

/// Writes all of it from `offset` on. Threads can share the file.
pub fn write_all_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    file.write_all_at(bytes, offset)
}

/// Makes a file for [`crate::NewFile`]. It fails if there is something of this name.
pub(crate) fn create_new(path: &Path, access: Access, replaced: &Path) -> io::Result<File> {
    let (mode, exactly) = match access {
        Access::Usual => (0o666, false),
        Access::GroupReads => (0o640, false),
        Access::EverybodyReads => (0o664, true),
        Access::Kept => match fs::metadata(replaced) {
            Ok(old) => (old.permissions().mode(), true),
            Err(_) => (0o666, false),
        },
    };
    let file = create_with_mode(path, mode)?;
    if exactly && let Err(error) = file.set_permissions(Permissions::from_mode(mode)) {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(file)
}

fn create_with_mode(path: &Path, mode: u32) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
}

/// Makes a file that only this user, and root, can open. It fails with `AlreadyExists` if there is something of this name,
/// even a link that leads nowhere.
pub fn private_file(path: &Path) -> io::Result<File> {
    create_with_mode(path, 0o600)
}

/// Gives a file the name of another, which is gone then.
pub(crate) fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Returns when the disk knows the names in the directory of `path`.
pub(crate) fn sync_directory_of(path: &Path) -> io::Result<()> {
    let directory = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    match sync_to_medium(&File::open(directory.unwrap_or(Path::new(".")))?) {
        // some file systems cannot do it, and there is nothing else to be done
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

/// Keeps others who take this lock away from a directory, until it is dropped. It is a `flock` on the directory itself, so
/// there is no file that other programs would wonder about.
#[derive(Debug)]
pub struct DirLock {
    directory: File,
    unsupported: Option<io::Error>,
}

impl DirLock {
    /// `None` when somebody has it, in this process or in another.
    pub fn take(directory: &Path) -> io::Result<Option<Self>> {
        let directory = File::open(directory)?;
        let unsupported = match directory.try_lock() {
            Ok(()) => None,
            Err(TryLockError::WouldBlock) => return Ok(None),
            // some network filesystems have no locks
            Err(TryLockError::Error(error)) => Some(error),
        };
        Ok(Some(Self {
            directory,
            unsupported,
        }))
    }

    /// Why the filesystem does not lock the directory, if it does not. Then nobody is kept away.
    pub fn unsupported(&self) -> Option<&io::Error> {
        self.unsupported.as_ref()
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        // closing would do, but a process that is being started right now may have inherited the directory
        let _ = self.directory.unlock();
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, symlink};

    use super::*;

    #[test]
    fn a_file_that_many_make_at_once_is_there_for_all() {
        let dir = tempfile::tempdir().unwrap();
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        for round in 0..50 {
            let path = dir.path().join(round.to_string());
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        start.wait();
                        open_shared(|| options.open(&path)).unwrap();
                    });
                }
            });
        }
        let nowhere = open_shared(|| options.open(dir.path().join("none/file")));
        assert_eq!(nowhere.unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_private_file_is_new() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let mode = |file: File| file.metadata().unwrap().mode() & 0o777;
        assert_eq!(mode(private_file(&at("key")).unwrap()), 0o600);

        symlink(at("nowhere"), at("link")).unwrap();
        for name in ["key", "link"] {
            let error = private_file(&at(name)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        }
        crate::write_private_file(&at("link"), b"secret").unwrap();
        assert!(!at("nowhere").exists());
        assert_eq!(fs::read(at("link")).unwrap(), b"secret");
        assert_eq!(mode(File::open(at("link")).unwrap()), 0o600);

        fs::create_dir(at("directory")).unwrap();
        assert!(crate::write_private_file(&at("directory"), b"").is_err());
    }
}
