// SPDX-License-Identifier: GPL-3.0-or-later
//! Fatal errors: they are logged, the daemon is told, and the process ends.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use nd_text::uuid::Uuid;
use tracing::subscriber::DefaultGuard;

use crate::logger::Logger;
use crate::queue::{FLUSH, STALL};
use crate::system;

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
    let deadline = Instant::now() + STALL;
    system::write_stderr(&Default::default(), text.as_bytes(), deadline);
}

/// Ends the process when the fatal statement is done, also when a panic unwinds out of it: a thread that only
/// dies would leave the daemon running.
#[doc(hidden)]
#[must_use]
pub struct Ending {
    file: &'static str,
    line: u32,
    /// Takes the event to stderr when no logger is there to take it.
    _fallback: Option<DefaultGuard>,
}

impl Ending {
    pub fn end(self) -> ! {
        self.exit()
    }

    fn exit(&self) -> ! {
        if !LOGGED.get() {
            complain(&format!(
                "FATAL at {}@{}, and it could not be logged\n",
                self.line, self.file
            ));
        }
        // on Windows this end knows nothing of what is registered with `at_exit`
        crate::flush();
        std::process::exit(1)
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        self.exit()
    }
}

#[doc(hidden)]
pub fn begin(file: &'static str, line: u32, function: &str) -> Ending {
    if IN_FATAL.replace(true) {
        complain(&format!(
            "\nRECURSIVE FATAL STATEMENTS, latest from {function}() of {line}@{file}, EXITING NOW! {}\n",
            crate::msgid::FATAL
        ));
        nd_sys::exit_now(1);
    }
    if THREADS_IN_FATAL.fetch_add(1, Ordering::SeqCst) > 0 {
        complain(&format!(
            "\nCONCURRENT FATAL from {function}() of {line}@{file}, deferring to the first fatal and exiting.\n"
        ));
        // the first one may be waiting for the logs
        std::thread::sleep(FLUSH + Duration::from_secs(2));
        nd_sys::exit_now(1);
    }
    let installed = tracing::dispatcher::get_default(|d| d.downcast_ref::<Logger>().is_some());
    let fallback = (!installed).then(|| {
        tracing::subscriber::set_default(Logger::new("netdata", Uuid::default()).subscriber())
    });
    Ending {
        file,
        line,
        _fallback: fallback,
    }
}

/// Whether this thread is ending the process: what it logs now has to be written before it goes on.
pub(crate) fn in_progress() -> bool {
    IN_FATAL.get()
}

pub(crate) fn logged() {
    LOGGED.set(true);
}

/// Logs a fatal error, calls the hook of the daemon and ends the process with code 1.
///
/// It takes what `tracing::error!` takes, and inherits the fields of the current spans.
#[macro_export]
macro_rules! fatal {
    ($($args:tt)+) => {{
        let ending = $crate::fatal::begin(file!(), line!(), module_path!());
        $crate::tracing::error!(nd_fatal = true, $($args)+);
        ending.end()
    }};
}
