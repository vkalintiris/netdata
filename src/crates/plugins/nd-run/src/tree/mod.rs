// SPDX-License-Identifier: GPL-3.0-or-later
//! `--supervise-tree`: runs the command as a child and stays until none of its descendants is left, for callers that
//! must know when a command has really released what it used.
//!
//! The caller reads one line from the status pipe:
//!
//! - `NDTREE1 <raw wait status>`: how the command ended, sent when no descendant is left;
//! - `NDTREE1 unavailable`: this system cannot supervise a tree, and nothing was started.
//!
//! Without a line the caller must assume that something still runs. The exit code repeats how the command ended; it is
//! 126 for all that went wrong here. When the caller also gave a directory for it, [`completion`] records the end for
//! a caller that is gone by then.
//!
//! See [`exec_helpers::supervision`] for how the end of the tree is known. The supervisor has no more rights than the
//! command, so the command must not gain any, or it could not be stopped: this is why `no_new_privs` is set here.
//!
//! The command runs as the same user, for which the supervisor is a process like any other of its own. So the
//! supervisor keeps no descriptor but those of the protocol, and is not dumpable: then only root may trace it or open
//! its files in `/proc`. It may still read them itself.

mod completion;
mod descendants;

use std::ffi::CString;
use std::os::fd::BorrowedFd;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

use exec_helpers::supervision::{ProtocolPipes, Remaining, Supervisor, reap_ended};
use exec_helpers::{complain, exit_code_of, sys};
use nix::errno::Errno;
use nix::sys::prctl;
use nix::unistd::Pid;

use self::completion::Record;
use crate::request::TreeProtocol;
use crate::{CANNOT_RUN, code_of_failed_exec};

/// Runs the command to the end of its last descendant and returns the exit code of this program.
pub fn run(protocol: &TreeProtocol, command: &[CString], environment: &[CString]) -> u8 {
    // The command does not inherit this: the start of a program resets it.
    if let Err(error) = prctl::set_dumpable(false) {
        complain(format_args!("nd-run: tree supervision: {}", error.desc()));
        return CANNOT_RUN;
    }
    let record = match protocol.completion.as_ref().map(Record::claim).transpose() {
        Ok(record) => record,
        Err(why) => {
            complain(format_args!(
                "nd-run: invalid or used tree completion record: {why}"
            ));
            return CANNOT_RUN;
        }
    };
    let of_record = record.as_ref().map(Record::descriptors);
    let pipes = ProtocolPipes::claim(
        protocol.control,
        protocol.status,
        of_record.as_ref().map_or(&[], |both| both.as_slice()),
    );
    let Some(pipes) = pipes else {
        if has_no_children() {
            finish(record);
        }
        complain("nd-run: tree supervision requires private protocol descriptors");
        return CANNOT_RUN;
    };

    let of_protocol = [
        pipes.descriptors().as_slice(),
        of_record.as_ref().map_or(&[], |both| both.as_slice()),
    ]
    .concat();
    match start(command, environment, &of_protocol) {
        Ok((supervisor, child)) => {
            let status = supervise(&supervisor, child, &pipes);
            finish(record);
            report(status, &pipes)
        }
        Err(why) => {
            if has_no_children() {
                finish(record);
                pipes.send("NDTREE1 unavailable\n");
            }
            complain(format_args!(
                "nd-run: tree supervision is not possible: {why}"
            ));
            CANNOT_RUN
        }
    }
}

/// Starts the command, or says why this system cannot supervise it; then nothing was started. Of the descriptors that
/// the caller left open, only `kept` stay.
fn start(
    command: &[CString],
    environment: &[CString],
    kept: &[BorrowedFd<'_>],
) -> Result<(Supervisor, Pid), String> {
    sys::close_from_except(3, kept).map_err(|error| format!("descriptors: {error}"))?;
    descendants::can_be_listed()?;
    let failed = |what: &'static str| move |error: Errno| format!("{what}: {}", error.desc());

    let supervisor = Supervisor::begin().map_err(failed("setup"))?;
    prctl::set_no_new_privs().map_err(failed("no_new_privs"))?;
    if prctl::get_no_new_privs() != Ok(true) {
        return Err("no_new_privs has no effect".into());
    }
    let child = sys::fork(|| {
        if let Err(error) = supervisor.restore_signals_of_caller() {
            complain(format_args!("nd-run: tree signals: {}", error.desc()));
            return CANNOT_RUN;
        }
        if let Err(error) = sys::close_from(3) {
            complain(format_args!("nd-run: tree descriptors: {error}"));
            return CANNOT_RUN;
        }
        let error = sys::exec_in_path(command, environment);
        complain(format_args!("nd-run: tree execvp: {}", error.desc()));
        code_of_failed_exec(error)
    })
    .map_err(failed("fork"))?;
    Ok((supervisor, child))
}

/// Waits until the command ends or has to, kills all descendants, and returns when none is left: how the command
/// ended, if that is known.
fn supervise(supervisor: &Supervisor, child: Pid, pipes: &ProtocolPipes) -> Option<ExitStatus> {
    let mut ended = None;
    let mut stop = false;
    let mut told = false;
    let mut tell_once = |what: &str| {
        if !std::mem::replace(&mut told, true) {
            complain(format_args!("nd-run: {what}; tree supervision goes on"));
        }
    };
    loop {
        // Once the command is reaped, another descendant may get its number.
        let command = if ended.is_none() {
            child
        } else {
            Pid::from_raw(0)
        };
        let reaped = reap_ended(command);
        ended = ended.or(reaped.command);
        stop |= ended.is_some();

        let pause = match reaped.remaining {
            Remaining::Nothing => return ended,
            Remaining::Unknown => 0,
            // Not only signals wake it: a child made by clone() may end without SIGCHLD.
            Remaining::Running => 1000,
            Remaining::Failed(error) => {
                stop = true;
                tell_once(error.desc());
                1000
            }
        };
        // Again in each round: a killed process leaves its children to the supervisor.
        if stop && let Err(error) = descendants::kill_children() {
            tell_once(&format!("cannot kill all descendants: {error}"));
        }
        stop |= supervisor.wait((!stop).then_some(pipes), None, pause);
    }
}

fn report(status: Option<ExitStatus>, pipes: &ProtocolPipes) -> u8 {
    let Some(status) = status else {
        complain("nd-run: tree command outcome unavailable");
        return CANNOT_RUN;
    };
    if pipes.send(&format!("NDTREE1 {}\n", status.into_raw())) {
        exit_code_of(status)
    } else {
        CANNOT_RUN
    }
}

/// Records that nothing is left. What the caller reads from the pipe stays true when this fails.
fn finish(record: Option<Record>) {
    if let Some(record) = record
        && let Err(error) = record.publish()
    {
        complain(format_args!(
            "nd-run: cannot persist tree completion; retain pending ownership: {error}"
        ));
    }
}

/// Whether the kernel says that this process has no child, not even one from before it became this program.
fn has_no_children() -> bool {
    matches!(reap_ended(Pid::from_raw(0)).remaining, Remaining::Nothing)
}
