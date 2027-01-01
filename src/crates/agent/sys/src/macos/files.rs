// SPDX-License-Identifier: GPL-3.0-or-later
//! Descriptors and Unix sockets.

use std::ffi::{CStr, OsStr, c_char, c_int, c_uint};
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use nix::sys::socket::{UnixAddr, bind};
use nix::sys::stat::fstat;

use super::{proc, volfs};

/// Closes the open descriptors from `first` to `last`, or marks them with a flag, as the call of Linux and FreeBSD does, which
/// is missing here. Async-signal-safe.
///
/// A descriptor that a library of the system guards must not be closed: that kills the process. At the start of a program
/// there are none.
///
/// # Safety
///
/// As for `close()` of each of them, unless they are only marked.
pub(crate) unsafe fn close_range(first: c_uint, last: c_uint, flags: c_uint) -> c_int {
    let Ok(process) = proc::info::<libc::proc_bsdinfo>(proc::this(), libc::PROC_PIDTBSDINFO, 0)
    else {
        return -1;
    };
    // the table of descriptors has this size, so there are none above
    for fd in first..=last.min(process.pbi_nfiles) {
        let fd = fd.cast_signed();
        // SAFETY: the caller vouches for what it closes; a number that is not open is an error, which changes nothing.
        unsafe {
            match flags {
                0 => libc::close(fd),
                _ => libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC),
            }
        };
    }
    0
}

/// The path of what is open. `None` for what has none.
pub fn path_of(fd: impl AsFd) -> Option<PathBuf> {
    let mut path: [c_char; libc::PATH_MAX as usize] = [0; _];
    // SAFETY: there is room for a path of the longest kind
    let result = unsafe { libc::fcntl(fd.as_fd().as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) };
    let path = super::sysctl::text_in(&path);
    (result != -1 && !path.is_empty()).then(|| OsStr::from_bytes(&path).into())
}

/// Gives a Unix socket the name `name` in an open directory. There is no `bindat()`, but the directory has a path that nobody
/// can lead elsewhere.
pub fn bind_in(socket: impl AsFd, dir: impl AsFd, name: &OsStr) -> io::Result<()> {
    if Path::new(name).file_name() != Some(name) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = fstat(dir)?;
    let address = UnixAddr::new(volfs::path_of(&dir).join(name).as_path())?;
    bind(socket.as_fd().as_raw_fd(), &address).map_err(|error| volfs::explain(&dir, error.into()))
}

/// The numbers of the open descriptors.
pub fn open_descriptors() -> Vec<c_int> {
    let open = proc::list::<libc::proc_fdinfo>(proc::this(), libc::PROC_PIDLISTFDS, 0);
    open.unwrap_or_default()
        .into_iter()
        .map(|open| open.proc_fd)
        .collect()
}

/// Where the link leads that an open descriptor holds.
pub(super) fn read_link(link: impl AsFd) -> io::Result<PathBuf> {
    let mut target = vec![0u8; libc::PATH_MAX as usize + 1];
    let fd = link.as_fd().as_raw_fd();
    // SAFETY: there is room for as many bytes, and one stays for the zero that the call does not write
    let length = unsafe { libc::freadlink(fd, target.as_mut_ptr().cast(), target.len() - 1) };
    if length < 0 {
        return Err(io::Error::last_os_error());
    }
    let target = CStr::from_bytes_until_nul(&target).map_err(io::Error::other)?;
    Ok(OsStr::from_bytes(target.to_bytes()).into())
}

#[cfg(test)]
mod tests {
    use std::os::fd::IntoRawFd;

    use super::*;
    use crate::unix::{close_from, close_range_on_exec};

    /// Does something only as the child of the next one: it closes what belongs to the test harness.
    #[test]
    fn closes_as_the_parent_wants() {
        if std::env::var_os("ND_SYS_TEST_CLOSES").is_none() {
            return;
        }
        let null = || std::fs::File::open("/dev/null").unwrap();
        let low = null().into_raw_fd();
        // above the first table of descriptors of a process
        let high = crate::unix::duplicate_above(null().as_fd(), 500).unwrap();
        let high = high.into_raw_fd();
        let flags = |fd| unsafe { libc::fcntl(fd, libc::F_GETFD) };
        for fd in [low, high] {
            unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        }
        assert!([low, high].iter().all(|fd| open_descriptors().contains(fd)));
        assert_eq!(crate::open_files(), Some(open_descriptors().len() as u64));
        close_range_on_exec(high.unsigned_abs(), u32::MAX).unwrap();
        assert_eq!((flags(low), flags(high)), (0, libc::FD_CLOEXEC));
        unsafe { close_from(3) };
        let left = open_descriptors();
        let gone = flags(low) == -1 && flags(high) == -1 && left.iter().all(|fd| *fd < 3);
        crate::exit_now(if gone { 42 } else { 1 });
    }

    #[test]
    fn a_range_is_marked_or_closed() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "macos::files::tests::closes_as_the_parent_wants"])
            .env("ND_SYS_TEST_CLOSES", "1")
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(42), "{child:?}");
    }
}
