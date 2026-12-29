// SPDX-License-Identifier: GPL-3.0-or-later
//! Fatal errors: they are logged, the daemon is told, and the process ends.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::{sink, sys};

/// The name of the field that marks the event of a [`fatal!`](crate::fatal!).
pub(crate) const MARK: &str = "nd_fatal";

/// What the hook of the daemon learns about a fatal error, for its status file.
#[derive(Debug, Clone)]
pub struct Fatal {
    pub file: &'static str,
    pub line: u32,
    /// The module path: Rust has no name of the enclosing function.
    pub function: &'static str,
    pub message: String,
    /// `"<number>, <description>"`, when the call gave an `errno` field.
    pub errno: Option<String>,
    pub thread: String,
}

thread_local! {
    static IN_FATAL: Cell<bool> = const { Cell::new(false) };
    static LOGGED: Cell<bool> = const { Cell::new(false) };
}

static THREADS_IN_FATAL: AtomicUsize = AtomicUsize::new(0);

fn complain(text: &str) {
    // no lock: the first fatal may hold the one of stderr
    sink::write_stderr(&Default::default(), text.as_bytes());
}

#[doc(hidden)]
pub fn begin(file: &str, line: u32, function: &str) {
    if IN_FATAL.replace(true) {
        complain(&format!(
            "\nRECURSIVE FATAL STATEMENTS, latest from {function}() of {line}@{file}, EXITING NOW! {}\n",
            crate::msgid::FATAL
        ));
        sys::exit_now(1);
    }
    if THREADS_IN_FATAL.fetch_add(1, Ordering::SeqCst) > 0 {
        complain(&format!(
            "\nCONCURRENT FATAL from {function}() of {line}@{file}, deferring to the first fatal and exiting.\n"
        ));
        std::thread::sleep(Duration::from_secs(2));
        sys::exit_now(1);
    }
}

pub(crate) fn logged() {
    LOGGED.set(true);
}

#[doc(hidden)]
pub fn end(file: &str, line: u32) -> ! {
    if !LOGGED.get() {
        complain(&format!(
            "FATAL at {line}@{file}, and it could not be logged\n"
        ));
    }
    std::process::exit(1)
}

/// Logs a fatal error, calls the hook of the daemon and ends the process with code 1.
///
/// It takes what `tracing::error!` takes, and inherits the fields of the current spans.
#[macro_export]
macro_rules! fatal {
    ($($args:tt)+) => {{
        $crate::fatal::begin(file!(), line!(), module_path!());
        $crate::tracing::error!(nd_fatal = true, $($args)+);
        $crate::fatal::end(file!(), line!())
    }};
}
