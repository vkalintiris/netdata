// SPDX-License-Identifier: GPL-3.0-or-later
//! The parts of [`nd_files`](crate) for Windows.
//!
//! A pipe and a device can stand where a file is expected, as `\\.\pipe\x` and `CON` do. They are told by what is open,
//! before anything is read. Modes do nothing here: who may use a file is what its access list says, which is usually
//! that of its directory, and under `Program Files` every user can read that.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, absolute};
use std::ptr;
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_TYPE_CHAR, FILE_TYPE_DISK, GetFileType,
};

pub use crate::msys::{name_of_disk, name_on_disk};
use crate::{Links, not_regular, read, refused};

/// Full access for SYSTEM, the administrators and the owner, which what is in a directory inherits, and nothing that the
/// directory above would add: as `nd_sys::private_file` makes files.
const PRIVATE: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)";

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
/// use. A directory that is there is left as it is: see [`make_private`]. The mode is that of Unix.
pub fn create_private_dir(path: &Path, _mode: u32) -> io::Result<()> {
    private_dir(path)
}

fn private_dir(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        private_dir(parent)?;
    }
    match fs::create_dir(path) {
        // nothing is in it yet
        Ok(()) => make_private(path).inspect_err(|_| {
            let _ = fs::remove_dir(path);
        }),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(e) => Err(e),
    }
}

/// Takes from a file, or from a directory and what is in it, what the directory above lets others do. For what an agent
/// of C or an installer left.
pub fn make_private(path: &Path) -> io::Result<()> {
    // the list would go to whatever the link leads to
    if fs::symlink_metadata(path)?.is_symlink() {
        return Err(refused("it is a link".to_owned()));
    }
    let mut name: Vec<u16> = absolute(path)?.as_os_str().encode_wide().collect();
    name.push(0);
    let list = List::private()?;
    // SAFETY: the name ends in zero, and the list lives as long as `list`; owner, group and audit are not set
    let result = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            list.dacl,
            ptr::null(),
        )
    };
    match result {
        ERROR_SUCCESS => Ok(()),
        error => Err(io::Error::from_raw_os_error(error.cast_signed())),
    }
}

/// [`PRIVATE`] in the form in which Windows takes it.
struct List {
    descriptor: PSECURITY_DESCRIPTOR,
    /// Inside of the descriptor.
    dacl: *const ACL,
}

impl List {
    fn private() -> io::Result<Self> {
        let text: Vec<u16> = PRIVATE.encode_utf16().chain([0]).collect();
        let mut list = Self {
            descriptor: ptr::null_mut(),
            dacl: ptr::null(),
        };
        let (mut present, mut dacl, mut by_default) = (0, ptr::null_mut(), 0);
        // SAFETY: the text ends in zero, and there is room for all that comes back; the list is taken from the
        // descriptor that the first call made
        let done = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &raw mut list.descriptor,
                ptr::null_mut(),
            ) != 0
                && GetSecurityDescriptorDacl(
                    list.descriptor,
                    &raw mut present,
                    &raw mut dacl,
                    &raw mut by_default,
                ) != 0
        };
        // an absent list would let everybody in
        if !done || present == 0 || dacl.is_null() {
            return Err(io::Error::last_os_error());
        }
        list.dacl = dacl;
        Ok(list)
    }
}

impl Drop for List {
    fn drop(&mut self) {
        if !self.descriptor.is_null() {
            // SAFETY: the conversion allocated it for us, and nobody has it after this
            unsafe { LocalFree(self.descriptor) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::process::Command;

    use super::*;

    /// The access list of a file as text.
    fn access(path: &Path) -> String {
        let script = "(Get-Acl -LiteralPath $env:ND_PATH).Sddl";
        let found = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .env("ND_PATH", path)
            .output()
            .unwrap();
        assert!(found.status.success());
        let text = String::from_utf8_lossy(&found.stdout);
        let list = text.trim().split_once("D:").unwrap().1;
        list.to_owned()
    }

    fn is_private(path: &Path) -> bool {
        // each entry ends with the one that it is for
        access(path)
            .split(')')
            .filter_map(|entry| entry.rsplit_once(';'))
            .all(|(_, who)| ["SY", "BA", "OW"].contains(&who))
    }

    #[test]
    fn what_is_made_private_inherits_nothing_and_passes_that_on() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("key"), "secret").unwrap();
        assert!(!is_private(&old.join("key")));
        make_private(&old).unwrap();
        assert!(is_private(&old) && is_private(&old.join("key")));
        assert_eq!(read(&old.join("key"), 6).unwrap(), b"secret");

        let new = dir.path().join("a").join("b");
        create_private_dir(&new, 0o700).unwrap();
        File::create(new.join("token"))
            .unwrap()
            .write_all(b"t")
            .unwrap();
        for path in [&dir.path().join("a"), &new, &new.join("token")] {
            assert!(is_private(path), "{}", path.display());
        }

        fs::write(dir.path().join("file"), "").unwrap();
        make_private(&dir.path().join("file")).unwrap();
        assert!(is_private(&dir.path().join("file")));
        let missing = make_private(&dir.path().join("missing")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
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
        assert!(make_private(&link).is_err());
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
