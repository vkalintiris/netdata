// SPDX-License-Identifier: GPL-3.0-or-later

//! Gives the Agent the directories it writes to. It cannot create them or take them over itself, because it never runs
//! as root.

use crate::launcher::Account;
use crate::sys::check;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File, Permissions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
use std::path::{Component, Path};

struct Directory {
    /// Names the variable that has the path.
    variable: &'static str,
    /// Of a new one. The same as in tmpfiles.conf.
    mode: libc::mode_t,
    /// Whether the account also gets one that belongs to root.
    take_over: bool,
}

const DIRECTORIES: [Directory; 4] = [
    Directory {
        variable: "NETDATA_CACHE_DIR",
        mode: 0o755,
        take_over: true,
    },
    Directory {
        variable: "NETDATA_LIB_DIR",
        mode: 0o770,
        take_over: true,
    },
    Directory {
        variable: "NETDATA_LOG_DIR",
        mode: 0o755,
        take_over: true,
    },
    // The service manager creates it, for root and the group of the Agent.
    Directory {
        variable: "NETDATA_RUN_DIR",
        mode: 0o755,
        take_over: false,
    },
];

/// Never fails: the Agent says what it cannot work without.
pub fn prepare(env: &BTreeMap<String, String>, account: &Account) {
    for directory in &DIRECTORIES {
        let Some(path) = env.get(directory.variable) else {
            continue;
        };
        match give(Path::new(path), directory, account) {
            Ok(true) => crate::log(&format!("gave '{path}' to the user of the Agent")),
            Ok(false) => {}
            Err(e) => crate::log(&format!(
                "cannot give '{path}' to the user of the Agent: {e}"
            )),
        }
    }
}

/// Returns whether there was something to do. What is in the directory stays as it is.
fn give(path: &Path, directory: &Directory, account: &Account) -> Result<bool, String> {
    // This follows links, but only to learn that nothing has to be done.
    let missing = match fs::metadata(path) {
        Ok(found) if found.uid() != 0 || !directory.take_over => return Ok(false),
        Ok(_) => false,
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) => return Err(e.to_string()),
    };
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err("it is not a path of a directory".into());
    };
    let parent = open_trusted(parent)?;
    let name = c_string(name)?;
    if missing {
        // SAFETY: the name is a valid string.
        check(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) })
            .map_err(|e| format!("cannot create it: {e}"))?;
    }
    let opened = open_directory(Some(&parent), &name, libc::O_RDONLY)?;
    if missing {
        opened
            .set_permissions(Permissions::from_mode(directory.mode))
            .map_err(|e| e.to_string())?;
    }
    fchown(&opened, Some(account.uid), Some(account.gid)).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Opens a directory that only root can change, and to which only such directories lead. Whoever could change one of
/// them could have a directory of their choice given to the account.
pub fn open_trusted(path: &Path) -> Result<File, String> {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err("the path is not absolute".into());
    }
    let mut directory = open_directory(None, c"/", libc::O_PATH)?;
    loop {
        let meta = directory.metadata().map_err(|e| e.to_string())?;
        if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err("users other than root can change a directory above it".into());
        }
        directory = match parts.next() {
            None => return Ok(directory),
            Some(Component::Normal(name)) => {
                open_directory(Some(&directory), &c_string(name)?, libc::O_PATH)?
            }
            Some(_) => return Err("the path has '..' in it".into()),
        };
    }
}

pub fn open_directory(
    parent: Option<&File>,
    name: &CStr,
    how: libc::c_int,
) -> Result<File, String> {
    let parent = parent.map_or(libc::AT_FDCWD, |p| p.as_raw_fd());
    let flags = how | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: the name is a valid string, and the new descriptor is owned by nobody else.
    let opened = check(unsafe { libc::openat(parent, name.as_ptr(), flags) })
        .map(|fd| unsafe { File::from_raw_fd(fd) });
    opened.map_err(|e| match e.raw_os_error() {
        Some(libc::ENOTDIR | libc::ELOOP) => {
            format!("'{}' is a link, or no directory", name.to_string_lossy())
        }
        _ => format!("'{}': {e}", name.to_string_lossy()),
    })
}

pub fn c_string(name: &OsStr) -> Result<CString, String> {
    CString::new(name.as_bytes()).map_err(|e| e.to_string())
}
