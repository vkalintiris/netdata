// SPDX-License-Identifier: GPL-3.0-or-later
//! What a command inherits of the caller's signals.
//!
//! Two things survive the start of a program: a signal that is ignored, and a signal that is blocked. Netdata does
//! both with SIGPIPE, and so does the Rust runtime with the first. A command that inherits either keeps running after
//! Netdata closed its output, and Netdata may not kill a command that runs as root.

use nix::sys::signal::{SigSet, SigmaskHow, Signal, sigprocmask};

use crate::sys::{self, Disposition, set_disposition};

/// Gives SIGPIPE its usual effect. All other signals stay as the caller, or the service manager before it, set them.
///
/// A failure is no reason to refuse the command: the calls cannot fail for a signal that exists.
pub fn restore_sigpipe() {
    let _ = set_disposition(Signal::SIGPIPE, Disposition::Default);
    let mut pipe = SigSet::empty();
    pipe.add(Signal::SIGPIPE);
    let _ = sigprocmask(SigmaskHow::SIG_UNBLOCK, Some(&pipe), None);
}

/// Gives all signals, the real time ones too, their usual effect, so that the caller decides nothing about a command
/// that runs as root.
pub fn reset_all() {
    sys::reset_dispositions();
    let _ = sigprocmask(SigmaskHow::SIG_SETMASK, Some(&SigSet::empty()), None);
}
