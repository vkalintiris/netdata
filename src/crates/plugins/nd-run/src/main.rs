// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs a command without privileges.
//!
//! Collectors use it for commands that somebody else wrote or configured: whatever privileges the collector has, the
//! command gets none of them. In the order of the work:
//!
//! 1. [`request`]: what the arguments ask for.
//! 2. [`identity`]: the account of Netdata, or `nobody`, becomes the user of the process, and all capabilities go.
//! 3. One of three things:
//!    - [`environment`] builds the environment of the command, and the command replaces this program;
//!    - [`tree`] (Linux) runs the command as a child and stays until none of its descendants is left;
//!    - [`file_reader`] reads one file for a caller that may not trust its own rights.
//!
//! The command gets stdin, stdout and stderr, and no other descriptor; the two parts of this program that stay, the
//! supervisor and the file reader, keep none either that they do not use. A collector with privileges may have opened files
//! that the command must not read, and forgotten to close one. Nobody passes a descriptor on purpose: the callers use
//! the three, and those of the protocol of [`tree`] are for this program only.
//!
//! A command can still gain privileges by a setuid program, as the plugins of Nagios do. Only [`tree`] forbids it.

#![forbid(unsafe_code)]

mod environment;
mod file_reader;
mod identity;
mod request;
#[cfg(target_os = "linux")]
mod tree;

use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;

use exec_helpers::{complain, signals, sys};
use nix::errno::Errno;

use crate::request::{Action, Request};

/// The command could not be run, although it was found.
const CANNOT_RUN: u8 = 126;

fn main() -> ExitCode {
    exec_helpers::exit_on_panic("nd-run", CANNOT_RUN);
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if arguments.is_empty() {
        let _ = io::stdout().write_all(request::help().as_bytes());
        return ExitCode::FAILURE;
    }
    match run(&arguments) {
        Ok(code) => ExitCode::from(code),
        Err(why) => {
            complain(format_args!("nd-run: {why}"));
            ExitCode::FAILURE
        }
    }
}

/// Returns the exit code, or why nothing was started.
fn run(arguments: &[OsString]) -> Result<u8, String> {
    let request = Request::parse(arguments)?;
    // The caller may have privileges that the author of its environment has not. The libraries that look up the
    // account must not find variables there.
    let of_caller: Vec<_> = std::env::vars_os().collect();
    sys::clear_environment();

    let account = identity::unprivileged_account()?;
    identity::drop_privileges(&account)?;

    let (command, preserve) = match &request.action {
        Action::ReadFile(file) => {
            if nix::unistd::geteuid().is_root() {
                return Err("the file reader requires an unprivileged identity".into());
            }
            signals::restore_sigpipe();
            close_files_of_caller()?;
            return Ok(file_reader::run(file));
        }
        Action::Command {
            preserve_environment,
        } => (&request.command, *preserve_environment),
        Action::Supervise(_) => (&request.command, false),
    };
    let environment = environment::build(&account, of_caller.into_iter(), preserve)
        .map_err(|error| format!("cannot build the environment: {error}"))?;

    #[cfg(target_os = "linux")]
    if let Action::Supervise(protocol) = &request.action {
        return Ok(tree::run(protocol, command, &environment));
    }

    signals::restore_sigpipe();
    close_files_of_caller()?;
    let error = sys::exec_in_path(command, &environment);
    complain(format_args!("execvp: {}", error.desc()));
    Ok(code_of_failed_exec(error))
}

fn close_files_of_caller() -> Result<(), String> {
    sys::close_from(3).map_err(|error| format!("cannot close the files of the caller: {error}"))
}

/// As all programs that run others say it, so that the caller can tell it from the exit code of the command.
fn code_of_failed_exec(error: Errno) -> u8 {
    if error == Errno::ENOENT {
        127
    } else {
        CANNOT_RUN
    }
}
