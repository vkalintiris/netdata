// SPDX-License-Identifier: GPL-3.0-or-later
//! How the daemon opens the files that it reads and writes, and who may use those with secrets.
//!
//! On every system:
//! - [`read`] and [`open_regular`] take only regular files, and never wait for a pipe or a device that stands in their
//!   place.
//! - [`read_users_text`] reads what a user edits, with whatever editor.
//! - [`create_private_dir`] and [`make_private`] keep ordinary users away from a directory or a file. Files with secrets
//!   are made by `nd_sys::private_file`, `write_private_file` and `replace_file`.
//! - [`name_on_disk`] and [`name_of_disk`] translate the names of files which the agent of C finds again.
//!
//! On Unix also how root opens files for the user that the daemon becomes, and how it gives them to that user:
//! - A path is walked with one descriptor for each directory. A link on the way is followed where nobody but root can
//!   replace the entries, and where root made it in a directory of root that a group can write, as `/var/log` often is.
//!   Any other link may only lead to what belongs to the user of the daemon already.
//! - What is open is checked, not what the path named before. Only then it is emptied or given away.
//! - A file with several names is used and given away only if it belongs to the user already.
//!
//! `user` is always who the daemon will run as. For a process that is not root the system itself keeps these rules, and
//! the paths are opened as they are. Windows changes no user: there the access lists alone keep these rules.

#![cfg_attr(unix, forbid(unsafe_code))]

use std::io::{self, Read as _};
use std::path::Path;

// read only where names are translated, so its tests run everywhere
#[cfg(any(windows, test))]
mod msys;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use system::{
    create_private_dir, make_private, name_of_disk, name_on_disk, open_identity, open_regular,
    read_named,
};
// there is no giving away of files and there are no sockets of Unix elsewhere
#[cfg(unix)]
pub use unix::{
    Log, SocketPlace, Stream, give, give_dir, is_for_root_alone, links_of_others,
    make_place_for_socket, open_log, open_own_dir, open_pid_file,
};

/// The user and the group that files are given to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Owner {
    pub uid: u32,
    pub gid: u32,
}

/// What [`open_regular`] does when the path itself is a link. Links on the way to it are followed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Links {
    Followed,
    Refused,
}

fn refused(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

fn not_regular() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "it is not a regular file")
}

/// Reads a whole configuration file of at most `most` bytes. Nothing but a regular file is read; the null device is an
/// empty one.
pub fn read(path: &Path, most: u64) -> io::Result<Vec<u8>> {
    let file = system::open_config(path)?;
    let mut data = Vec::new();
    file.take(most.saturating_add(1)).read_to_end(&mut data)?;
    check_size(&data, most)?;
    Ok(data)
}

fn check_size(data: &[u8], most: u64) -> io::Result<()> {
    if u64::try_from(data.len()).is_ok_and(|length| length <= most) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::FileTooLarge,
        format!("it has more than {most} bytes"),
    ))
}

/// [`read`], for a text.
pub fn read_text(path: &Path, most: u64) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&read(path, most)?).into_owned())
}

/// [`read_text`] for a file that users edit: [`users_text`] of it.
pub fn read_users_text(path: &Path, most: u64) -> io::Result<String> {
    let data = read(path, most)?;
    Ok(String::from_utf8_lossy(users_text(&data)?).into_owned())
}

/// The bytes of a file that users edit, after the mark of UTF-8 that Notepad of Windows writes. A file that starts with a
/// mark of UTF-16, as PowerShell 5 writes it with `>`, is an error: read as it is, it would be rubbish.
pub fn users_text(data: &[u8]) -> io::Result<&[u8]> {
    match data {
        [0xff, 0xfe, ..] | [0xfe, 0xff, ..] => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "it is UTF-16, which is not read. Save it as UTF-8",
        )),
        [0xef, 0xbb, 0xbf, text @ ..] => Ok(text),
        text => Ok(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_of_a_user_may_start_with_a_mark() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.conf");
        std::fs::write(&path, b"\xef\xbb\xbf[global]").unwrap();
        assert_eq!(read_users_text(&path, 100).unwrap(), "[global]");
        assert_eq!(users_text(b"a\xef\xbb\xbf").unwrap(), b"a\xef\xbb\xbf");
        for utf16 in [b"\xff\xfea\0", b"\xfe\xff\0a"] {
            std::fs::write(&path, utf16).unwrap();
            let refused = read_users_text(&path, 100).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
        }
    }
}
