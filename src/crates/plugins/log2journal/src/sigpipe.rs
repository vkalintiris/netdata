// SPDX-License-Identifier: GPL-3.0-or-later
//! The one `unsafe` call of the program.

use nix::sys::signal::{SigHandler, Signal, signal};

/// Rust starts programs with `SIGPIPE` ignored. A filter in a shell pipeline has to end silently by that signal when
/// the reader of its output goes away, and shells and service managers expect the status that this gives.
pub fn die_on_closed_output() {
    // SAFETY: the default action is restored; no handler of ours runs, and no other thread exists yet.
    let _ = unsafe { signal(Signal::SIGPIPE, SigHandler::SigDfl) };
}
