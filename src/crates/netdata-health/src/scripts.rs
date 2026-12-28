// SPDX-License-Identifier: GPL-3.0-or-later
//! The processes that tell people of alerts, through the server of the Agent that starts all its programs. Both kinds of alerts
//! use it. Each has its own rules of when to wait, and for how long.

use std::ffi::CString;

use netdata_agent::processes::Process;
pub use netdata_agent::processes::Progress;

/// What a script that was stopped, or that nobody could wait for, is stored with.
pub const STOPPED: i32 = 128;

/// Has the shell run a line, see `Command::line`. `None` if that did not work, which is in the log of the Agent then.
pub fn start(line: Vec<u8>) -> Option<Process> {
    // the arguments have no NUL
    Process::run(&CString::new(line).ok()?)
}

/// Drops what holds scripts, all at once: it takes seconds to stop one that ignores its signal.
pub fn stop_together<T: Send>(all: Vec<T>) {
    std::thread::scope(|scope| {
        for one in all {
            scope.spawn(move || drop(one));
        }
    });
}
