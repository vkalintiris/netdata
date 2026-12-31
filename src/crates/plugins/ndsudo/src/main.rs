// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs a fixed list of commands as root for unprivileged collectors.
//!
//! The program is installed as `4750 root:netdata`: it starts with the privileges of root on behalf of a caller who
//! has none, and trusts nothing of that caller. In the order of the work:
//!
//! 1. [`privileges`]: root is laid down before the arguments are looked at. All that reads what the caller sent runs
//!    with the rights of the caller.
//! 2. [`arguments`]: the characters of all arguments are checked, and the values are put into the template that
//!    [`commands`], the table of all that can be run, has for the command. [`instance`] checks the one value that
//!    names a directory.
//! 3. [`privileges`]: the process becomes root, in all its identities.
//! 4. [`program`]: the executable is looked up in fixed directories.
//! 5. [`execute`]: the command replaces this program. It gets the arguments, stdin, stdout and stderr, and nothing else
//!    of the caller: no environment, no other descriptor, working directory, umask or setting of a signal.
//!
//! `tegrastats` (Linux) goes another way, see its module: the collector must be able to stop it, but an unprivileged
//! caller may not send signals to a process of root.
//!
//! The environment is hostile too. The first statement of [`main`] forgets it, so that no library finds a variable.
//! Nothing here reads one, nor does the message of a panic, which is replaced.
//!
//! `no_new_privs` is not set, since some of the commands change their identity by a setuid program of their own.

#![forbid(unsafe_code)]

mod arguments;
mod commands;
mod help;
mod instance;
mod platform;
mod privileges;
mod program;
mod refusal;
#[cfg(target_os = "linux")]
mod tegrastats;
mod trusted;

use std::convert::Infallible;
use std::ffi::{CStr, CString, OsString};
use std::process::ExitCode;

use exec_helpers::{complain, signals, sys};
use nix::sys::stat::{Mode, umask};
use nix::unistd::{chdir, execve};

use crate::privileges::Suspended;
use crate::refusal::Refusal;

fn main() -> ExitCode {
    sys::clear_environment();
    exec_helpers::exit_on_panic("ndsudo", refusal::INTERNAL_ERROR);
    let given: Vec<OsString> = std::env::args_os().skip(1).collect();
    match run(&given) {
        Ok(code) => code,
        Err(refusal) => {
            complain(&refusal);
            ExitCode::from(refusal.exit_code())
        }
    }
}

fn run(given: &[OsString]) -> Result<ExitCode, Refusal> {
    let privileges = Suspended::lay_down().map_err(Refusal::Privileges)?;
    umask(Mode::S_IWGRP | Mode::S_IWOTH);

    #[cfg(target_os = "linux")]
    if let Some((name, rest)) = given.split_first()
        && name == "tegrastats"
    {
        return Ok(ExitCode::from(tegrastats::supervise(rest, privileges)));
    }

    let (test, words) = match given.split_first() {
        None => return Err(Refusal::Usage("a command is required, see --help")),
        Some((first, rest)) if first == "--test" => (true, rest),
        Some(_) => (false, given),
    };
    let words = arguments::checked(words)?;
    let Some((&name, values)) = words.split_first() else {
        return Err(Refusal::Usage("a command is required after --test"));
    };
    if !test && matches!(name, "--help" | "-h") {
        help::print();
        return Ok(ExitCode::SUCCESS);
    }
    let command = commands::find(name).ok_or_else(|| Refusal::UnknownCommand(name.into()))?;
    let arguments = arguments::fill(command, values)?;

    if test {
        // As far as this copy can go: it may be one that is not installed.
        let privileges = privileges.become_root();
        let program = program::find(command)?;
        help::print_command_line(&program, &arguments);
        if let Err(error) = privileges {
            let refusal = Refusal::Privileges(error);
            complain(format_args!("WARNING: a real run would FAIL: {refusal}"));
        }
        return Ok(ExitCode::SUCCESS);
    }

    privileges.become_root().map_err(Refusal::Privileges)?;
    let program = program::find(command)?;
    match execute(&program, arguments)? {}
}

/// Replaces this program by the command.
fn execute(program: &CStr, arguments: Vec<CString>) -> Result<Infallible, Refusal> {
    chdir("/").map_err(|error| Refusal::Setup("change to the directory /", error.into()))?;
    signals::reset_all();
    sys::close_from(3).map_err(|error| Refusal::Setup("close the caller's files", error))?;

    let command_line = [vec![program.to_owned()], arguments].concat();
    let no_environment: [&CStr; 0] = [];
    execve(program, &command_line, &no_environment).map_err(Refusal::Execute)
}
