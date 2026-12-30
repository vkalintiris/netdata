// SPDX-License-Identifier: GPL-3.0-or-later
//! The two system calls that `nix` cannot make, see `nd-sys`.

use std::io;

use nix::unistd::Pid;

/// Marks every descriptor above stderr to be closed by `exec`. What the daemon opens itself is marked already; this
/// covers what it inherited and what C libraries open.
pub(crate) fn close_others_on_exec() {
    // It fails only on kernels older than 5.11, where children then inherit what was not marked.
    let _ = nd_sys::close_range_on_exec(3, u32::MAX);
}

/// Reaps an exited child and returns its raw wait status.
pub(crate) fn reap(pid: Pid) -> io::Result<i32> {
    nd_sys::wait_raw(pid.as_raw())
}
