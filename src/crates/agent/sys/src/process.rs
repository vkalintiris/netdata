// SPDX-License-Identifier: GPL-3.0-or-later
//! How a process ends, and how a parent learns of it.

use std::io;

/// Ends the process at once: no exit handlers, which could wait for what a dying process holds, or for threads that
/// still run. Async-signal-safe.
pub fn exit_now(code: i32) -> ! {
    // SAFETY: _exit() has no preconditions, it does not return and touches no memory of the process.
    unsafe { libc::_exit(code) }
}

/// Has `handler` called when the process ends by `exit()` or by the return of `main()`. `false` when it will not be.
pub fn at_exit(handler: extern "C" fn()) -> bool {
    // SAFETY: a function of this program stays valid until the end, and `extern "C"` lets no panic out of it.
    unsafe { libc::atexit(handler) == 0 }
}

/// Reaps an exited child and returns its raw wait status. `nix::sys::wait` cannot give the status of a child killed
/// by a real time signal.
pub fn wait_raw(pid: i32) -> io::Result<i32> {
    let mut status = 0;
    loop {
        // SAFETY: `status` is a valid place for the one integer that waitpid writes.
        let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
        if reaped == pid {
            return Ok(status);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
