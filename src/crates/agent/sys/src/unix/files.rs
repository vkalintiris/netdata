// SPDX-License-Identifier: GPL-3.0-or-later
//! Descriptors, and directories that can be trusted.

use std::io;
use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd};
use std::path::{Component, Path};

use nix::fcntl::{AT_FDCWD, FcntlArg, fcntl};
use nix::sys::stat::FileStat;

use crate::system::Pinned;

/// Closes the descriptors from `first` to `last`.
///
/// Fails on Linux older than 5.9.
///
/// # Safety
///
/// Nothing in this process may own one of them.
pub unsafe fn close_range(first: u32, last: u32) -> io::Result<()> {
    // SAFETY: the call takes three integers; the caller vouches for what it closes.
    match unsafe { crate::system::close_range(first, last, 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Closes all descriptors from `first` on, also on kernels without `close_range`.
///
/// # Safety
///
/// Nothing in this process may own one of them.
pub unsafe fn close_from(first: u32) {
    // SAFETY: the caller vouches for all of them.
    if unsafe { close_range(first, u32::MAX) }.is_ok() {
        return;
    }
    let first = i32::try_from(first).unwrap_or(i32::MAX);
    for fd in crate::system::open_descriptors()
        .into_iter()
        .filter(|fd| *fd >= first)
    {
        // SAFETY: the caller vouches for them; the one that listed the directory is closed already, which is an error only.
        unsafe { libc::close(fd) };
    }
}

/// Marks one descriptor to be closed by `exec`. A number that is not open is an error.
pub fn set_close_on_exec(fd: i32) -> io::Result<()> {
    // SAFETY: it changes a flag of the descriptor and nothing else.
    match unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Marks the open descriptors from `first` to `last` to be closed by `exec`. Async-signal-safe.
///
/// Fails on Linux older than 5.11.
pub fn close_range_on_exec(first: u32, last: u32) -> io::Result<()> {
    // the same on Linux and FreeBSD, and ours on macOS
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
    // SAFETY: the call takes three integers and only changes a flag of descriptors; it closes nothing.
    match unsafe { crate::system::close_range(first, last, CLOSE_RANGE_CLOEXEC) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// A copy of `fd` with the lowest free number from `lowest` on, closed by `exec`.
pub fn duplicate_above(fd: BorrowedFd<'_>, lowest: i32) -> io::Result<OwnedFd> {
    let copy = fcntl(fd, FcntlArg::F_DUPFD_CLOEXEC(lowest))?;
    // SAFETY: fcntl() has just made this descriptor, nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}

/// Opens a directory whose path only root can change: for programs that have more rights than their caller, who names it.
/// The descriptor serves to open what is in it, not to list it.
///
/// All directories of the absolute path belong to root, nobody else can write to them, and none is a link. Each is
/// checked on its own descriptor, and the next one is opened from that.
pub fn open_directory_of_root(path: &Path) -> Option<OwnedFd> {
    open_directory_of(0, Path::new("/"), path)
}

/// `root` stands for `/`.
fn open_directory_of(owner: u32, root: &Path, path: &Path) -> Option<OwnedFd> {
    let trusted = |(found, status): (Pinned, FileStat)| {
        let is_directory = status.st_mode & libc::S_IFMT == libc::S_IFDIR;
        let only_owner = status.st_uid == owner && status.st_mode & 0o022 == 0;
        let is_trusted = is_directory && only_owner && !found.has_hidden_rights();
        is_trusted.then(|| found.into_directory().ok())?
    };
    // without what `components()` leaves out: a slash or a dot at the end would make the kernel follow a link
    let mut parts = path.strip_prefix("/").ok()?.components();
    let start = trusted(Pinned::at(AT_FDCWD, root).ok()?)?;
    parts.try_fold(start, |directory, part| {
        let Component::Normal(name) = part else {
            return None;
        };
        trusted(Pinned::at(&directory, name).ok()?)
    })
}

#[cfg(test)]
mod tests {
    use std::fs::{Permissions, create_dir, set_permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    #[test]
    fn a_directory_is_trusted_when_only_the_owner_can_change_its_path() {
        let root = tempfile::tempdir().unwrap();
        let set_mode = |path: &str, mode| {
            set_permissions(root.path().join(path), Permissions::from_mode(mode)).unwrap();
        };
        let owner = nix::unistd::getuid().as_raw();
        let opens = |owner, path: &str| open_directory_of(owner, root.path(), path.as_ref());
        for name in ["host", "host/run"] {
            create_dir(root.path().join(name)).unwrap();
        }
        for path in ["", "host", "host/run"] {
            set_mode(path, 0o755);
        }
        for path in ["/", "/host", "/host/", "//host/./run"] {
            assert!(opens(owner, path).is_some(), "{path}");
        }
        for path in ["host", "", "/none", "/host/../host"] {
            assert!(opens(owner, path).is_none(), "{path}");
        }
        assert!(opens(owner + 1, "/host").is_none());
        // every directory of the path counts, the first and the last too
        for (path, mode) in [("", 0o775), ("host", 0o757), ("host/run", 0o1777)] {
            set_mode(path, mode);
            assert!(opens(owner, "/host/run").is_none(), "{path} {mode:o}");
            set_mode(path, 0o755);
        }
        symlink("host", root.path().join("link")).unwrap();
        for path in ["/link", "/link/", "/link/.", "/link/run"] {
            assert!(opens(owner, path).is_none(), "{path}");
        }
    }

    #[test]
    fn a_directory_of_a_user_is_not_of_root() {
        assert!(open_directory_of_root(Path::new("/")).is_some());
        let dir = tempfile::tempdir().unwrap();
        assert!(open_directory_of_root(dir.path()).is_none());
    }
}
