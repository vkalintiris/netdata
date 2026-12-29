// SPDX-License-Identifier: GPL-3.0-or-later
//! The two system calls that have no safe wrapper to use.

use std::io;

use nix::unistd::Pid;

/// Marks every descriptor above stderr to be closed by `exec`. What the daemon opens itself is marked already; this
/// covers what it inherited and what C libraries open.
pub(crate) fn close_others_on_exec() {
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
    // SAFETY: the call takes three integers and only changes a flag of descriptors; it closes nothing here.
    // It fails only on kernels older than 5.11, where children then inherit what was not marked.
    unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            CLOSE_RANGE_CLOEXEC,
        );
    }
}

/// Reaps an exited child and returns its raw wait status. `nix::sys::wait` cannot give the status of a child killed
/// by a real time signal.
pub(crate) fn reap(pid: Pid) -> io::Result<i32> {
    let mut status = 0;
    loop {
        // SAFETY: `status` is a valid place for the one integer that waitpid writes.
        let reaped = unsafe { libc::waitpid(pid.as_raw(), &mut status, 0) };
        if reaped == pid.as_raw() {
            return Ok(status);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
