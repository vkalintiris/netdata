// SPDX-License-Identifier: GPL-3.0-or-later
//! The step of the start that only a process with one thread, which has opened nothing, may take; and an end without steps.
#![allow(unsafe_code)]

use std::io;

use nix::sys::{
    signal::{SigHandler, Signal, signal},
    stat::{Mode, umask},
};

/// Removes the environment, closes what the caller left open besides stdin, stdout and stderr, and has children waited for
/// also when the caller ignores its own. With rights that the caller does not have, the working directory and the mode of new
/// files are not those of the caller either.
///
/// Refused when the process has other threads already.
pub(crate) fn leave_nothing_of_the_caller(is_privileged: bool) -> io::Result<()> {
    nd_sys::unix::clear_environment()?;
    // SAFETY: there is no other thread, and the program has not opened anything: this is the first thing it does.
    unsafe { nd_sys::unix::close_from(3) };
    // SAFETY: no handler is set.
    unsafe { signal(Signal::SIGCHLD, SigHandler::SigDfl) }?;
    if is_privileged {
        std::env::set_current_dir("/")?;
        umask(Mode::S_IRWXG | Mode::S_IRWXO);
    }
    Ok(())
}

/// Ends the process now. `exit` could wait for what a library does at the end, in a thread that hangs.
pub(crate) fn end_now(status: i32) -> ! {
    // SAFETY: always safe to call.
    unsafe { nix::libc::_exit(status) }
}
