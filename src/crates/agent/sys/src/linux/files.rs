// SPDX-License-Identifier: GPL-3.0-or-later
//! Descriptors and sockets. A name below `/proc/self/fd` leads to what is open, whatever happened to its path.

use std::ffi::{OsStr, c_int, c_uint};
use std::fs::{File, OpenOptions, Permissions};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use nix::sys::socket::{UnixAddr, bind};

fn name_of(fd: BorrowedFd<'_>) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

/// # Safety
///
/// As for `close()` of each of them.
pub(crate) unsafe fn close_range(first: c_uint, last: c_uint, flags: c_uint) -> c_int {
    // SAFETY: the call takes three integers; the caller vouches for what it closes. musl has no function for it.
    let result = unsafe { libc::syscall(libc::SYS_close_range, first, last, flags) };
    if result == 0 { 0 } else { -1 }
}

/// The path of what is open, or the kernel's name for what has none, such as `pipe:[7]`.
pub fn path_of(fd: impl AsFd) -> Option<PathBuf> {
    std::fs::read_link(name_of(fd.as_fd())).ok()
}

/// Opens the terminal of `fd` once more to write to it. The new descriptor does not block, and that of others stays as it is.
pub fn reopen_terminal(fd: impl AsFd) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(name_of(fd.as_fd()))
}

/// Gives a Unix socket the name `name` in an open directory.
pub fn bind_in(socket: impl AsFd, dir: impl AsFd, name: &OsStr) -> io::Result<()> {
    if Path::new(name).file_name() != Some(name) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = name_of(dir.as_fd()).join(name);
    let address = UnixAddr::new(path.as_path())?;
    Ok(bind(socket.as_fd().as_raw_fd(), &address)?)
}

/// Lets all users connect to a Unix socket that has no name yet. The file gets the mode of the socket, less the umask.
pub fn allow_all_to_connect(socket: impl AsFd) -> io::Result<()> {
    File::from(socket.as_fd().try_clone_to_owned()?).set_permissions(Permissions::from_mode(0o666))
}

/// Lets all users connect to the Unix socket whose file is `file`, opened with `O_PATH`.
pub(crate) fn open_socket_to_all(file: impl AsFd) -> io::Result<()> {
    std::fs::set_permissions(name_of(file.as_fd()), Permissions::from_mode(0o666))
}

/// The numbers of the open descriptors. One may be gone already: that of the listing.
pub fn open_descriptors() -> Vec<c_int> {
    std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect()
}
