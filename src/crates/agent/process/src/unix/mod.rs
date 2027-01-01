// SPDX-License-Identifier: GPL-3.0-or-later
//! Children on Unix: process groups, signals, and a shell that ends the groups when the daemon is gone.

mod descriptors;
mod keeper;
#[cfg(target_os = "macos")]
mod newer_bash;
mod process;
mod spawn;

#[cfg(not(target_os = "macos"))]
use std::borrow::Cow;
use std::ffi::OsString;
use std::io;
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::Signal;
use nix::unistd::{AccessFlags, access};
use tokio::net::unix::pipe;

pub(crate) use self::keeper::Keeper as Guardian;
pub(crate) use self::process::{Process, start, start_aside};
use crate::child::Exit;
use crate::command::Command;

/// The end of a pipe that the daemon keeps.
pub(crate) type End = OwnedFd;
/// What a child writes.
pub type ReadPipe = pipe::Receiver;
pub(crate) type WritePipe = pipe::Sender;

pub(crate) fn reader(end: End) -> io::Result<ReadPipe> {
    pipe::Receiver::from_owned_fd(end)
}

/// `None` when nobody reads it any more: FreeBSD tells nothing of a pipe whose reader was gone when it was registered, and
/// a write would wait for ever.
pub(crate) fn writer(end: End) -> io::Result<Option<WritePipe>> {
    let pipe = pipe::Sender::from_owned_fd(end)?;
    Ok((!has_no_reader(&pipe)).then_some(pipe))
}

fn has_no_reader(pipe: &pipe::Sender) -> bool {
    let mut look = [PollFd::new(pipe.as_fd(), PollFlags::POLLOUT)];
    let gone = PollFlags::POLLHUP | PollFlags::POLLERR;
    poll(&mut look, PollTimeout::ZERO).is_ok()
        && look
            .iter()
            .any(|p| p.revents().is_some_and(|e| e.intersects(gone)))
}

/// The program that runs shell lines.
const SHELL: &str = "/bin/sh";

/// Whether a script or program can be started here. Its start tells.
#[cfg(not(target_os = "macos"))]
pub fn can_start(_: &Path) -> bool {
    true
}

/// The shell that a script needs instead of the one of its first line.
#[cfg(not(target_os = "macos"))]
pub fn interpreter_of(_: &Path) -> Option<&'static Path> {
    None
}

/// A line of [`Command::shell`] with that shell.
#[cfg(not(target_os = "macos"))]
pub(crate) fn with_interpreter(line: &[u8]) -> Cow<'_, [u8]> {
    line.into()
}

#[cfg(target_os = "macos")]
pub(crate) use self::newer_bash::with_interpreter;
#[cfg(target_os = "macos")]
pub use self::newer_bash::{can_start, interpreter_of};

/// A line as the shell gets it.
pub(crate) fn line(line: &[u8]) -> OsString {
    OsString::from_vec(line.to_vec())
}

pub(crate) fn exit_of(status: ExitStatus) -> Exit {
    match status.signal().map(Signal::try_from) {
        None => status.code().map_or(Exit::Unknown, Exit::Code),
        Some(Ok(Signal::SIGTERM | Signal::SIGPIPE)) => Exit::Stopped,
        Some(Ok(Signal::SIGKILL)) => Exit::Killed,
        Some(_) => Exit::Crashed,
    }
}

/// How the files of plugins end.
pub(crate) const PLUGIN_SUFFIXES: &[&str] = &[".plugin", "_plugin", "-plugin"];

/// The plugins that run only when somebody enables them.
pub(crate) const OFF_BY_DEFAULT: &[&str] = &["slabinfo", "otelcol"];

pub(crate) const HAS_IPMI: bool = true;

/// Plugins that are obsolete only on this system.
pub(crate) const OBSOLETE: &[&str] = &[];

pub(crate) fn is_executable(path: &Path) -> bool {
    access(path, AccessFlags::X_OK).is_ok()
}

/// A plugin with its arguments. The command options are shell text, as they are in C: `exec %s %d %s`.
pub(crate) fn plugin_command(path: &Path, update_every: u32, options: &str) -> Command {
    Command::shell(plugin_line(path, update_every, options))
}

fn plugin_line(path: &Path, update_every: u32, options: &str) -> OsString {
    let mut line = OsString::from("exec ");
    line.push(shell_word(path));
    line.push(format!(" {update_every} {options}"));
    line
}

/// A path as one word of a shell line.
fn shell_word(path: &Path) -> OsString {
    let text = path.as_os_str().as_bytes();
    let plain = |c: &u8| c.is_ascii_alphanumeric() || b"/._-+:@%,=".contains(c);
    if !text.is_empty() && text.iter().all(plain) {
        return path.into();
    }
    let mut out = vec![b'\''];
    for &c in text {
        if c == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(c);
        }
    }
    out.push(b'\'');
    OsString::from_vec(out)
}

/// What `PATH` ends with after what the daemon inherited.
const PATH_EXTRA: [&str; 4] = ["/sbin", "/usr/sbin", "/usr/local/bin", "/usr/local/sbin"];

pub(crate) const PATH_OF_NOBODY: &str = "/bin:/usr/bin";

pub(crate) fn path_extra() -> Vec<PathBuf> {
    PATH_EXTRA.map(PathBuf::from).into()
}

/// A path in the one form in which plugins get it. Plugins of one agent find each other by the text of `NETDATA_RUN_DIR`,
/// so the daemon has to use this form of it too.
pub fn native_path(path: &Path) -> PathBuf {
    path.to_owned()
}

/// Changes the variables of plugins where this system differs.
#[cfg(not(target_os = "macos"))]
pub(crate) fn adapt_variables(_: &mut Vec<(String, OsString)>) {}

/// Changes the variables of plugins where this system differs.
#[cfg(target_os = "macos")]
pub(crate) fn adapt_variables(variables: &mut Vec<(String, OsString)>) {
    // else the allocator of macOS keeps large blocks that were freed: `macos-logs` held up to 2 GB of what the framework of
    // the log had freed
    variables.push(("MallocLargeCache".to_owned(), "0".into()));
}

#[cfg(test)]
mod tests;
