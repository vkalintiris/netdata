// SPDX-License-Identifier: GPL-3.0-or-later
//! Sends one command to a running daemon, and ends with the code it answers. The arguments are the command; without
//! any it is a line of the standard input.

#![forbid(unsafe_code)]

use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut command = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if command.is_empty() {
        // without any input this stays empty, which the daemon refuses
        let _ = io::stdin().read_line(&mut command);
    }
    let answer = nd_cli::ask(&nd_cli::channel_of_daemon(), &command);
    if let Some(text) = answer.text {
        let written = if answer.informative {
            writeln!(io::stdout(), "{text}")
        } else {
            writeln!(io::stderr(), "{text}")
        };
        // a closed pipe is no reason to change the code of the daemon
        let _ = written;
    }
    ExitCode::from(answer.code)
}
