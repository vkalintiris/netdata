// SPDX-License-Identifier: GPL-3.0-or-later
//! Files on disks: reading and writing at a place, who may read them, locks, free space.

use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use crate::replace::Access;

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

/// Makes a [`private_file`] with this content, in the place of what has the name, even a link. So nobody can have it open
/// from before. It is not there for a moment, and nothing is left of one that cannot be written.
pub fn write_private_file(path: &Path, content: &[u8]) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    private_file(path)?.write_all(content).inspect_err(|_| {
        // the error of the write is the one to report
        let _ = fs::remove_file(path);
    })
}

/// Returns when the disk knows the names in the directory of `path`.
pub(crate) fn sync_directory_of(path: &Path) -> io::Result<()> {
    let directory = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    match File::open(directory.unwrap_or(Path::new(".")))?.sync_all() {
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, symlink};

    use super::*;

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
        write_private_file(&at("link"), b"secret").unwrap();
        assert!(!at("nowhere").exists());
        assert_eq!(fs::read(at("link")).unwrap(), b"secret");
        assert_eq!(mode(File::open(at("link")).unwrap()), 0o600);

        fs::create_dir(at("directory")).unwrap();
        assert!(write_private_file(&at("directory"), b"").is_err());
    }

    #[test]
    fn a_directory_is_locked_once() {
        let dir = tempfile::tempdir().unwrap();
        let first = DirLock::take(dir.path()).unwrap().unwrap();
        // the test means nothing where the file system has no locks
        if first.unsupported().is_none() {
            assert!(DirLock::take(dir.path()).unwrap().is_none());
        }
        drop(first);
        assert!(DirLock::take(dir.path()).unwrap().is_some());
        assert!(DirLock::take(&dir.path().join("none")).is_err());
    }

    #[test]
    fn a_place_in_a_file_is_read_and_written() {
        let file = tempfile::tempfile().unwrap();
        write_all_at(&file, b"0123456789", 5).unwrap();
        let mut some = [0; 4];
        read_exact_at(&file, &mut some, 11).unwrap();
        assert_eq!(&some, b"6789");
        let error = read_exact_at(&file, &mut some, 12).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(read_at(&file, &mut some, 13).unwrap(), 2);
        assert_eq!(read_at(&file, &mut some, 15).unwrap(), 0);
    }

    #[test]
    fn the_space_of_a_missing_path_is_an_error() {
        assert!(free_space(Path::new("/")).is_ok());
        assert!(free_space(Path::new("/no such path")).is_err());
    }
}
