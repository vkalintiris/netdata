// SPDX-License-Identifier: GPL-3.0-or-later
//! The logs in the way of Linux, FreeBSD and macOS; `windows.rs` has the same names.

#[cfg(not(target_os = "macos"))]
mod memfd;
/// macOS has neither such files nor a journal, which is the only one to take them.
#[cfg(target_os = "macos")]
mod memfd {
    pub(super) fn send_memfd(
        _: &std::os::unix::net::UnixDatagram,
        _: &[u8],
        _: bool,
    ) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}
mod output;
mod service;

pub(crate) use nd_sys::unix::{SYSLOG_FACILITIES, SYSLOG_SOCKET};
pub(crate) use output::{
    LogFile, StreamState, copy_of_stderr, let_go_of_output, name_of_stderr, redirect_stderr,
    write_given_stderr, write_stderr, write_stdout,
};
pub(crate) use service::{Connection, Service};

/// The output that every log has by default, if it is none of the files.
pub(crate) const DEFAULT_OUTPUT: Option<&str> = None;

/// What the numbers of errors are called in logfmt and JSON, and in the journal.
pub(crate) const ERROR_NAMES: (&str, &str) = ("errno", "ERRNO");

/// Where everything goes before netdata.conf is read.
pub(crate) fn early_service() -> Option<Service> {
    None
}
