// SPDX-License-Identifier: GPL-3.0-or-later
//! Names by number: `/.vol/<device>/<inode>` leads to one object, whatever happens to its path. It follows a new name, and is
//! gone when the object is. File systems of a network, and some others, do not have it.

use std::io;
use std::path::{Path, PathBuf};

use nix::sys::stat::{FileStat, lstat};

/// The inode of the top directory, by convention.
const TOP: u64 = 2;

fn path(device: libc::dev_t, inode: u64) -> PathBuf {
    PathBuf::from(format!("/.vol/{device}/{inode}"))
}

/// The name of an object.
pub fn path_of(stat: &FileStat) -> PathBuf {
    path(stat.st_dev, stat.st_ino)
}

/// The error of a call with such a name. Without these names it says so: "not found" would mean that the object is gone.
pub fn explain(stat: &FileStat, error: io::Error) -> io::Error {
    if error.kind() != io::ErrorKind::NotFound || has_names(stat.st_dev) {
        return error;
    }
    io::Error::new(
        io::ErrorKind::Unsupported,
        "its file system has no names in /.vol, and by its path somebody could exchange it meanwhile",
    )
}

fn has_names(device: libc::dev_t) -> bool {
    Path::exists(&path(device, TOP))
}

/// The name of an object, when it still is there. A number can be given to another object later: that one is made at another
/// time.
pub fn path_if_same(stat: &FileStat) -> io::Result<PathBuf> {
    let path = path_of(stat);
    let now = lstat(&path).map_err(|error| explain(stat, error.into()))?;
    let marks = |s: &FileStat| {
        let kind = s.st_mode & libc::S_IFMT;
        (kind, s.st_birthtime, s.st_birthtime_nsec)
    };
    if marks(&now) != marks(stat) {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_object_keeps_its_name_by_number() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("first"), dir.path().join("second"));
        std::fs::write(&first, "").unwrap();
        let stat = lstat(&first).unwrap();
        std::fs::rename(&first, &second).unwrap();
        let found = lstat(&path_if_same(&stat).unwrap()).unwrap();
        assert_eq!(found.st_ino, lstat(&second).unwrap().st_ino);
        let mut other = stat;
        other.st_birthtime_nsec += 1;
        assert!(path_if_same(&other).is_err());
        std::fs::remove_file(&second).unwrap();
        let gone = path_if_same(&stat).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_file_system_without_names_is_told_from_a_file_that_is_gone() {
        let null = lstat("/dev/null").unwrap();
        let refused = path_if_same(&null).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::Unsupported);
    }
}
