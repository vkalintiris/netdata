// SPDX-License-Identifier: GPL-3.0-or-later
//! The two system calls that `nix` cannot make, see `nd-sys`.

use std::io;

use nix::unistd::Pid;

/// Marks every descriptor above stderr to be closed by `exec`. What the daemon opens itself is marked already; this
/// covers what it inherited and what C libraries open. It runs in the daemon, so nothing may be closed here.
pub(crate) fn close_others_on_exec() {
    // fails on Linux older than 5.11, and on FreeBSD 14
    if nd_sys::unix::close_range_on_exec(3, u32::MAX).is_err() {
        mark_open_on_exec();
    }
}

/// The same, one by one, for the descriptors that are open now.
fn mark_open_on_exec() {
    for fd in nd_sys::unix::open_descriptors()
        .into_iter()
        .filter(|fd| *fd > 2)
    {
        // the one of the listing may be gone already
        let _ = nd_sys::unix::set_close_on_exec(fd);
    }
}

/// Reaps an exited child and returns its raw wait status.
pub(crate) fn reap(pid: Pid) -> io::Result<i32> {
    nd_sys::unix::wait_raw(pid.as_raw())
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use nix::fcntl::{FcntlArg, FdFlag, fcntl};

    use super::*;

    #[test]
    fn without_close_range_each_descriptor_is_marked() {
        let file = std::fs::File::open("/dev/null").unwrap();
        // `dup` makes a copy that `exec` keeps
        let copy = nix::unistd::dup(&file).unwrap();
        assert!(copy.as_raw_fd() > 2);
        mark_open_on_exec();
        let flags = fcntl(&copy, FcntlArg::F_GETFD).unwrap();
        assert!(FdFlag::from_bits_truncate(flags).contains(FdFlag::FD_CLOEXEC));
    }
}
