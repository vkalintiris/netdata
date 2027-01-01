// SPDX-License-Identifier: GPL-3.0-or-later
//! The parts of [`nd_files`](crate) for Windows.
//!
//! A pipe and a device can stand where a file is expected, as `\\.\pipe\x` and `CON` do. They are told by what is open,
//! before anything is read.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::Path;
use std::time::Duration;

use nd_sys::windows::create_private_directory;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_TYPE_CHAR, FILE_TYPE_DISK, GetFileType,
};

pub use crate::msys::{name_of_disk, name_on_disk};
use crate::{Links, not_regular, read, refused};

fn kind(file: &File) -> u32 {
    // SAFETY: the handle is open while the file is borrowed
    unsafe { GetFileType(file.as_raw_handle()) }
}

/// A pipe that is opened learns nothing about us, and cannot act as this process.
fn open(options: &OpenOptions, path: &Path, flags: u32) -> io::Result<File> {
    options
        .clone()
        // anonymous
        .security_qos_flags(0)
        // without this a directory is "access denied", and not told to be no file
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | flags)
        .open(path)
}

fn reading() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    options
}

pub fn open_regular(path: &Path, options: &OpenOptions, links: Links) -> io::Result<File> {
    let flags = match links {
        Links::Followed => 0,
        Links::Refused => {
            // before options that empty a file can do so to a link
            if fs::symlink_metadata(path).is_ok_and(|found| found.is_symlink()) {
                return Err(refused("it is a link".to_owned()));
            }
            FILE_FLAG_OPEN_REPARSE_POINT
        }
    };
    let file = open(options, path, flags)?;
    if kind(&file) != FILE_TYPE_DISK {
        return Err(not_regular());
    }
    let found = file.metadata()?;
    if links == Links::Refused && found.file_type().is_symlink() {
        return Err(refused("it is a link".to_owned()));
    }
    if found.is_dir() {
        return Err(not_regular());
    }
    // a file that is stored in another way, as deduplication does it, is read through the ordinary way only
    if links == Links::Refused && found.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return open(options, path, 0);
    }
    Ok(file)
}

/// What [`read`] reads.
pub(crate) fn open_config(path: &Path) -> io::Result<File> {
    // `NUL` names the null device in every directory
    let null = path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("NUL"));
    if null {
        let file = open(&reading(), path, 0)?;
        if kind(&file) == FILE_TYPE_CHAR {
            return Ok(file);
        }
    }
    open_regular(path, &reading(), Links::Followed)
}

/// No pipe of Windows stands among the files where a command line would name one, so this is [`read`].
pub fn read_named(path: &Path, most: u64, _patience: Duration) -> io::Result<Vec<u8>> {
    read(path, most)
}

/// Opens the file with the identity of the node to read it.
pub fn open_identity(path: &Path, _user: Option<u32>) -> io::Result<File> {
    open_regular(path, &reading(), Links::Followed)
}

/// Makes a directory, and those above it that are missing, which only SYSTEM, the administrators and their owner can
/// use. A directory that is there is left as it is. The mode is that of Unix.
pub fn create_private_dir(path: &Path, _mode: u32) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        create_private_dir(parent, _mode)?;
    }
    match create_private_directory(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::process::Command;

    use super::*;

    #[test]
    fn a_private_directory_is_made_with_those_above_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("b");
        for _ in 0..2 {
            create_private_dir(&path, 0o700).unwrap();
        }
        assert!(path.is_dir());
        fs::write(dir.path().join("file"), "").unwrap();
        assert!(create_private_dir(&dir.path().join("file"), 0o700).is_err());
    }

    #[test]
    fn a_pipe_a_device_and_a_directory_are_not_read() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(Path::new("NUL"), 5).unwrap(), b"");
        // the pipes of the system have no server for this name
        let none = read(Path::new(r"\\.\pipe\nd-files-none"), 5).unwrap_err();
        assert_eq!(none.kind(), io::ErrorKind::NotFound);
        for path in [dir.path(), Path::new("CON")] {
            assert!(read(path, 5).is_err(), "{}", path.display());
        }
    }

    #[test]
    fn a_link_is_refused_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let (target, link) = (dir.path().join("target"), dir.path().join("link"));
        fs::create_dir(&target).unwrap();
        // a junction needs no right, unlike a symbolic link
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success());
        let refused = open_regular(&link, &reading(), Links::Refused).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        let file = target.join("file");
        fs::write(&file, "x").unwrap();
        open_regular(&link.join("file"), &reading(), Links::Refused).unwrap();
        let mut text = String::new();
        open_identity(&file, None)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "x");
    }
}
