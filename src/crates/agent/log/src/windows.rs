// SPDX-License-Identifier: GPL-3.0-or-later
//! The logs in the way of Windows; `unix.rs` has the same names.

mod calls;
mod event_log;
mod output;
mod service;

pub use event_log::EventLog;
pub(crate) use output::{
    LogFile, StreamState, copy_of_stderr, let_go_of_output, name_of_stderr, redirect_stderr,
    write_given_stderr, write_stderr, write_stdout,
};
pub(crate) use service::{Connection, Service, early_service};

/// There is no syslog.
pub(crate) const SYSLOG_SOCKET: &str = "";
pub(crate) const SYSLOG_FACILITIES: &[(&str, u8)] = &[];

/// The output that every log has by default: the event log.
pub(crate) const DEFAULT_OUTPUT: Option<&str> = Some("etw");

/// What the numbers of errors are called in logfmt and JSON, and in the journal.
pub(crate) const ERROR_NAMES: (&str, &str) = ("winerror", "WINERROR");

/// Whether a service takes the finished lines of plugins. A service of Windows has no stderr that somebody could read.
pub(crate) const SERVICE_TAKES_LINES: bool = true;
