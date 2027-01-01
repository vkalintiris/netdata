// SPDX-License-Identifier: GPL-3.0-or-later
//! `systemd-cat-native` reads structured log entries from stdin and sends them to a log.
//!
//! An entry is a group of `NAME=value` lines, ended by an empty line or by the end of the input. Text given with
//! `--newline` (by default the two characters `\n`) becomes a real newline in values.
//!
//! The entries go one of three ways:
//!
//! - [`local`]: to the socket of a `systemd-journald` of this host, one datagram for each entry;
//! - [`remote`] (`--url`): in batches over HTTP or HTTPS to `systemd-journal-remote`;
//! - [`netdata`] (`--log-as-netdata`, what the shell scripts of Netdata use): to wherever Netdata logs, as its
//!   environment variables say (journal, syslog or stderr; on Windows the event log).
//!
//! Windows has no journal of the host: there only the last two ways work. What differs is in `unix.rs` and `windows.rs`.
//!
//! [`input`] splits stdin into lines, [`entry`] writes fields in the format of the journal, [`journal`] is the
//! socket.

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod cli;
mod entry;
mod input;
#[cfg(unix)]
mod journal;
#[cfg(unix)]
mod local;
mod netdata;
mod remote;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

use std::io::Write as _;
use std::process::ExitCode;

/// A complaint of the program itself. It does not fail when stderr is closed.
macro_rules! complain {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}
pub(crate) use complain;

/// Shows what is about to be sent (`--verbose`), with the bytes that cannot be printed in hex.
pub(crate) fn show_sending(scope: &str, data: &[u8]) {
    let mut line = format!("SENDING {scope}: ");
    for &byte in data {
        if byte == b' ' || byte.is_ascii_graphic() {
            line.push(char::from(byte));
        } else {
            line.push_str(&format!("[{byte:02X}]"));
        }
    }
    complain!("{line}");
}

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1);
    let socket_of_netdata = std::env::var_os("NETDATA_SYSTEMD_JOURNAL_PATH");
    let options = match cli::parse(args, socket_of_netdata) {
        Ok(cli::Command::Run(options)) => options,
        // status 1 is what callers have always got for the help
        Ok(cli::Command::Help) => {
            let _ = std::io::stderr().write_all(cli::help().as_bytes());
            return ExitCode::FAILURE;
        }
        Err(message) => {
            complain!("{message}");
            return ExitCode::FAILURE;
        }
    };

    let mut input = input::Lines::stdin();
    let succeeded = match &options.target {
        cli::Target::Netdata => netdata::run(&mut input, &options.newline),
        cli::Target::Journal(path) => {
            system::run_local(&mut input, path, &options.newline, options.verbose)
        }
        cli::Target::Remote(remote) => remote::run(&mut input, remote, &options),
    };
    if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
