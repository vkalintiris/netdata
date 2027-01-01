// SPDX-License-Identifier: GPL-3.0-or-later
//! The way to the background on macOS.
//!
//! A copy of a process that does not run a program is of little use there: the frameworks of Apple, which the collectors need,
//! refuse to work in it. So a start without `-D` starts the program again with the same arguments, and that process is the
//! daemon from the beginning. The first one waits until the daemon has opened what can fail, and ends with 0. When the daemon
//! ends before that, the first one ends with the same code: whoever starts the daemon learns of a problem, as on other
//! systems.
//!
//! In order: [`begin`] (is this the second process?), [`start`] (the first one stays in it), [`detach`] (the second one lets
//! the first go).

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::{CommandExt, ExitStatusExt, parent_id};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use nd_log::fatal;

use super::sys;
use crate::cmdline;

/// Tells the second process what it is: the id of the first.
const STARTER: &str = "NETDATA_STARTED_BY";

/// Where the second process says that it goes on alone.
static READY: Mutex<Option<File>> = Mutex::new(None);

/// Finds out whether this is the second process. Needs a process with one thread.
pub fn begin() {
    let Some(starter) = std::env::var_os(STARTER) else {
        return;
    };
    // the plugins are not to have it
    sys::remove_environment(STARTER);
    if starter.to_str() == Some(&parent_id().to_string())
        && let Ok(pipe) = io::stdin().as_fd().try_clone_to_owned()
    {
        *nd_base::lock(&READY) = Some(pipe.into());
        // the copy is the only one now: the first process sees the end of this one by it
        super::close_stdin();
    }
}

/// Starts the program again if this is the first process, which then ends here.
pub fn start(arguments: Vec<String>) {
    if nd_base::lock(&READY).is_some() {
        return;
    }
    // these are open files of this process, which the second one does not have
    let is_open_file = |file: String| file == "/dev/stdin" || file.starts_with("/dev/fd/");
    if cmdline::configuration(arguments).is_some_and(is_open_file) {
        fatal!(
            "With an open file as the configuration, Netdata cannot go to the background: use -D too."
        );
    }
    match run() {
        Ok(code) => sys::exit_now(code),
        Err(e) => fatal!("Cannot start the process that goes to the background: {e}"),
    }
}

/// The exit code of the first process.
fn run() -> io::Result<i32> {
    let (mut ready, pipe) = io::pipe()?;
    let mut arguments = std::env::args_os();
    let mut command = Command::new(std::env::current_exe()?);
    if let Some(name) = arguments.next() {
        command.arg0(name);
    }
    command
        .args(arguments)
        .env(STARTER, std::process::id().to_string())
        .stdin(Stdio::from(pipe));
    let mut daemon = command.spawn()?;
    // it holds the other end of the pipe too
    drop(command);
    if ready.read(&mut [0])? > 0 {
        return Ok(0);
    }
    let ended = daemon.wait()?;
    let of_signal = || ended.signal().map_or(1, |signal| 128 + signal);
    Ok(ended.code().unwrap_or_else(of_signal))
}

/// Leaves the session of the first process, and lets that end.
pub fn detach() {
    if let Err(e) = nix::unistd::setsid() {
        fatal!("Cannot become session leader: {e}");
    }
    if let Some(mut pipe) = nd_base::lock(&READY).take() {
        // if nobody waits any more, nobody has to know
        let _ = pipe.write_all(&[1]);
    }
}
