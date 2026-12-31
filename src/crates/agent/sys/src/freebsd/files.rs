// SPDX-License-Identifier: GPL-3.0-or-later
//! Descriptors and sockets. There is no name such as `/proc/self/fd/7` that leads to what is open, but calls that take a
//! descriptor do the same.

use std::ffi::{CStr, OsStr, c_int, c_uint};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use nix::sys::socket::{SockaddrLike, UnixAddr};

// `libc` has neither of them for FreeBSD
unsafe extern "C" {
    #[link_name = "close_range"]
    fn libc_close_range(first: c_uint, last: c_uint, flags: c_int) -> c_int;
    fn bindat(
        dir: c_int,
        socket: c_int,
        address: *const libc::sockaddr,
        size: libc::socklen_t,
    ) -> c_int;
}

fn check(result: c_int) -> io::Result<()> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// # Safety
///
/// As for `close()` of each of them.
pub(crate) unsafe fn close_range(first: c_uint, last: c_uint, flags: c_uint) -> c_int {
    // SAFETY: the call takes three integers; the caller vouches for what it closes.
    unsafe { libc_close_range(first, last, flags.cast_signed()) }
}

/// The path of what is open. `None` for what has none.
pub fn path_of(fd: impl AsFd) -> Option<PathBuf> {
    // SAFETY: plain numbers and texts, for which zero is valid
    let mut info: libc::kinfo_file = unsafe { std::mem::zeroed() };
    // the kernel fills only a structure of the size that it knows
    info.kf_structsize = c_int::try_from(size_of::<libc::kinfo_file>()).ok()?;
    // SAFETY: F_KINFO fills the structure of ours that the pointer leads to
    let result = unsafe { libc::fcntl(fd.as_fd().as_raw_fd(), libc::F_KINFO, &raw mut info) };
    check(result).ok()?;
    let path: Vec<u8> = info
        .kf_path
        .iter()
        .map(|c| c.cast_unsigned())
        .take_while(|c| *c != 0)
        .collect();
    (!path.is_empty()).then(|| std::ffi::OsString::from_vec(path).into())
}

/// Opens the terminal of `fd` once more to write to it. The new descriptor does not block, and that of others stays as it is.
pub fn reopen_terminal(fd: impl AsFd) -> io::Result<File> {
    // a name in /dev/fd would give a copy of the descriptor, which shares its flags with others
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(nix::unistd::ttyname(fd)?)
}

/// Gives a Unix socket the name `name` in an open directory.
pub fn bind_in(socket: impl AsFd, dir: impl AsFd, name: &OsStr) -> io::Result<()> {
    if Path::new(name).file_name() != Some(name) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let address = UnixAddr::new(name)?;
    let (dir, socket) = (dir.as_fd().as_raw_fd(), socket.as_fd().as_raw_fd());
    // SAFETY: the address lives longer than the call and has the size that it tells
    check(unsafe { bindat(dir, socket, address.as_ptr().cast(), address.len()) })
}

/// Lets all users connect to a Unix socket that has no name yet: the file gets all rights but those of the umask, and nobody
/// can set others before it is there.
pub fn allow_all_to_connect(_socket: impl AsFd) -> io::Result<()> {
    Ok(())
}

/// Lets all users connect to the Unix socket whose file is `file`, opened with `O_PATH`.
pub fn open_socket_to_all(file: impl AsFd) -> io::Result<()> {
    const ITSELF: &CStr = c"";
    // SAFETY: the name ends in zero
    check(unsafe {
        libc::fchmodat(
            file.as_fd().as_raw_fd(),
            ITSELF.as_ptr(),
            0o666,
            libc::AT_EMPTY_PATH,
        )
    })
}

/// The numbers of the open descriptors.
pub fn open_descriptors() -> Vec<c_int> {
    // no file system lists them, unless `fdescfs` is mounted. The kernel tells how many there are
    let open = super::open_files().and_then(|open| usize::try_from(open).ok());
    let limit = crate::open_files_limits().map_or(u64::MAX, |(soft, _)| soft);
    let limit = c_int::try_from(limit).unwrap_or(c_int::MAX);
    (0..limit)
        // SAFETY: it reads a flag; a number that is not open is an error
        .filter(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } != -1)
        .take(open.unwrap_or(0))
        .collect()
}
