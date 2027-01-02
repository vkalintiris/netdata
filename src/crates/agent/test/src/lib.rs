// SPDX-License-Identifier: GPL-3.0-or-later
//! Helpers for tests, for every crate. This crate needs none of ours, so unit tests can use it too.
//!
//! - [`wait_until`], [`wait_for`]: for what another thread, task or process does. Never a fixed `sleep`.
//! - [`in_time`], [`in_time_async`], [`end_of`]: for work that could hang, and for a thread that could.
//! - [`SetAtEnd`]: tells other threads that a test is over, also when it fails.
//! - [`alone!`], [`this_test!`], [`the_test!`]: a process for one test.
//! - [`Running`]: a child that does not outlive the test, its end and its output.
//! - [`write_files`]: a tree of files, such as a pretended `/proc`.
//! - [`write_program`]: a script that the test runs.
//! - [`HttpRequest`]: for a pretended server.
//! - [`Log`], [`on_each_line`]: what is logged.
//! - [`processor_time`]: whether work grows with the square of its input.
//! - [`Random`]: numbers that are the same in each run.
//! - [`has`]: for what is not on every machine.

mod again;
mod http;
mod log;
#[cfg(unix)]
mod processor;
mod random;
mod running;
mod wait;

use std::path::Path;

pub use again::{ThisTest, part};
pub use http::HttpRequest;
pub use log::{Log, on_each_line};
#[cfg(unix)]
pub use processor::processor_time;
pub use random::Random;
pub use running::Running;
pub use wait::{
    LIMIT, SetAtEnd, end_of, in_time, in_time_async, wait_for, wait_for_async, wait_until,
    wait_until_async,
};

/// Writes files below `directory`, with the directories that they need.
pub fn write_files(directory: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = directory.join(name);
        let parent = path.parent().expect("a file in a directory");
        std::fs::create_dir_all(parent).unwrap_or_else(|error| panic!("{parent:?}: {error}"));
        std::fs::write(&path, text).unwrap_or_else(|error| panic!("{path:?}: {error}"));
    }
}

/// Writes a script that can be run. Another process writes it: what a test beside this one starts would inherit our file open
/// for writing for a moment, and the system refuses to run such a file ("text file busy").
#[cfg(unix)]
pub fn write_program(path: &Path, script: &str) {
    let status = std::process::Command::new("sh")
        .args(["-c", "printf %s \"$2\" >\"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .arg(script)
        .status();
    assert!(status.is_ok_and(|status| status.success()), "{path:?}");
}

/// Set where everything that the tests can need is there, as in CI. Then a test that cannot run fails.
pub const ALL: &str = "ND_TEST_ALL";

/// Whether the machine has what a test needs, `what`. If not, the test should return; this says so, or fails with [`ALL`].
/// Not for what needs root or changes the machine: those tests are `#[ignore = "needs ..."]`.
#[must_use]
#[track_caller]
pub fn has(what: &str, is_there: bool) -> bool {
    if !is_there {
        assert!(
            std::env::var_os(ALL).is_none(),
            "{ALL} is set, and there is no {what}"
        );
        eprintln!(
            "not tested at {}: no {what}",
            std::panic::Location::caller()
        );
    }
    is_there
}

#[cfg(test)]
mod tests;
