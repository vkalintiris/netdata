// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs a fixed list of commands as root for unprivileged collectors.
//!
//! The program is installed as `4750 root:netdata`: it starts with the privileges of root on behalf of a caller who
//! has none, and trusts nothing of that caller. In the order of the work:
//!
//! 1. [`privileges`]: root is laid down before the arguments are looked at. All that reads what the caller sent runs
//!    with the rights of the caller.
//! 2. [`arguments`]: the characters of all arguments are checked, and the values are put into the template that
//!    [`commands`], the table of all that can be run, has for the command. [`device`] knows the devices that may be
//!    asked for, and [`instance`] checks the one value that names a directory.
//! 3. [`privileges`]: the process becomes root, in all its identities.
//! 4. [`program`]: the executable is looked up in fixed directories. On macOS, where a user may own some of them, it
//!    must be one that nobody but root can change, see [`trusted`].
//! 5. [`execute`]: the command replaces this program. It gets the arguments, stdin, stdout and stderr. The environment,
//!    other descriptors, working directory, umask, settings of signals, interval timers and the resource limits in
//!    [`exec_helpers::limits`] are not those of the caller.
//!
//! What stays is where the kernel counts and how it schedules the process: niceness, scheduling and I/O class, CPU
//! affinity, cgroup, score of the out-of-memory killer, process group, session, terminal, namespaces, and the limits
//! that are not in that list. A service manager sets these for Netdata, and the command is to run within them. On macOS
//! also the bootstrap port, by which a program finds the services of the system; nothing here asks one.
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
mod device;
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

use exec_helpers::{complain, limits, signals, sys};
use nix::sys::stat::{Mode, umask};
use nix::unistd::{chdir, execve};

use crate::privileges::Suspended;
use crate::program::Program;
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

    let words = arguments::checked(given)?;
    let (test, words) = match words.split_first() {
        None => return Err(Refusal::Usage("a command is required, see --help")),
        Some((&"--test", rest)) => (true, rest),
        Some(_) => (false, words.as_slice()),
    };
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
        help::print_command_line(&program.name, &arguments);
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

/// To be called as root: a user cannot raise a limit again.
fn drop_timers_and_limits_of_caller() -> Result<(), Refusal> {
    sys::stop_timers().map_err(|error| Refusal::Setup("stop the timers", error.into()))?;
    limits::set_fixed().map_err(|error| Refusal::Setup("set the resource limits", error.into()))
}

/// Replaces this program by the command.
fn execute(program: &Program, arguments: Vec<CString>) -> Result<Infallible, Refusal> {
    chdir("/").map_err(|error| Refusal::Setup("change to the directory /", error.into()))?;
    drop_timers_and_limits_of_caller()?;
    signals::reset_all();
    sys::close_from(3).map_err(|error| Refusal::Setup("close the caller's files", error))?;

    let command_line = [vec![program.name.clone()], arguments].concat();
    let no_environment: [&CStr; 0] = [];
    execve(&program.file, &command_line, &no_environment).map_err(Refusal::Execute)
}
