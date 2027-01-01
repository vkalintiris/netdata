// SPDX-License-Identifier: GPL-3.0-or-later
//! Children on Windows. Each is started by `CreateProcessW` in a job of its own, with exactly its three standard handles
//! and no window.
//!
//! - **The job** holds all that the child starts. It ends when its last handle closes, and only this process has one: so the
//!   system ends the children when the daemon is gone, in whatever way, and nothing like the keeper of Unix is needed.
//! - **The pipes** are named pipes, the only ones that can be read and written without a thread for each.
//! - **There are no signals.** A child is asked by `QUIT` and the end of its stdin, and then its job is ended.
//! - **There is no interpreter in the system.** `program` finds the one of a script. Those of Unix need a shell,
//!   which the installer does not bring: they run only if somebody has put a bash beside the agent.
//!
//! Other ways to start a process hand all inheritable handles down, and could catch one of a child that starts at the same
//! moment: its pipe would stay open after its end. So everything in the daemon starts children through this crate.

// the calls of Windows; above them everything is safe
#![allow(unsafe_code)]

mod handles;
mod job;
mod process;
mod program;

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::io::{IntoRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use nd_sys::windows::{INSTALL_ROOT_VARIABLE, install_root};
use tokio::net::windows::named_pipe::NamedPipeServer;

pub(crate) use self::process::{Process, start, start_aside};
use crate::child::Exit;
use crate::command::Command;
pub(crate) use crate::rules::PLUGIN_SUFFIXES;
use crate::{rules, shell_text};

/// None of the plugins that run only when somebody enables them exists here.
pub(crate) const OFF_BY_DEFAULT: &[&str] = &[];

/// Neither `ipmi.plugin` nor `freeipmi.plugin` exists here.
pub(crate) const HAS_IPMI: bool = false;

/// A shell script of older agents, in place of which go.d has a collector. There may be no shell to run it.
pub(crate) const OBSOLETE: &[&str] = &["ioping"];

/// On Unix a process watches over the children. Here their jobs do.
pub(crate) struct Guardian;

impl Guardian {
    pub fn start() -> io::Result<Self> {
        Ok(Self)
    }
}

/// The end of a pipe that the daemon keeps.
pub(crate) type End = OwnedHandle;
/// What a child writes.
pub type ReadPipe = NamedPipeServer;
pub(crate) type WritePipe = NamedPipeServer;

pub(crate) fn reader(end: End) -> io::Result<ReadPipe> {
    // SAFETY: it is a named pipe made for overlapped use, and is given away
    unsafe { NamedPipeServer::from_raw_handle(end.into_raw_handle()) }
}

/// Windows tells a writer that nobody reads, so there is always a pipe.
pub(crate) fn writer(end: End) -> io::Result<Option<WritePipe>> {
    reader(end).map(Some)
}

pub(crate) fn exit_of(status: ExitStatus) -> Exit {
    // there is always a code
    status
        .code()
        .map_or(Exit::Unknown, |code| rules::exit_of(code.cast_unsigned()))
}

/// The program that runs shell lines: a bash below the installation, if somebody has put one there. The installer brings
/// none, which the error says.
pub fn shell() -> io::Result<PathBuf> {
    let root = install_root().unwrap_or_default();
    let bash = Path::new(root).join(r"usr\bin\bash.exe");
    if bash.is_file() {
        return Ok(bash);
    }
    let text = format!("no shell for scripts: there is no '{}'", bash.display());
    Err(io::Error::new(io::ErrorKind::NotFound, text))
}

/// Windows has no such mark on a file.
pub(crate) fn is_executable(_: &Path) -> bool {
    true
}

/// A plugin with its arguments. No shell reads the command options here: `rules::line::words` splits them.
pub(crate) fn plugin_command(path: &Path, update_every: u32, options: &str) -> Command {
    let mut command = Command::new(path);
    command
        .arg(update_every.to_string())
        .args(rules::line::words(options));
    command
}

/// A path as one word of a shell line. The shell looks for a name without `/` in its `PATH`.
pub fn shell_word(path: impl AsRef<OsStr>) -> OsString {
    let Some(path) = path.as_ref().to_str() else {
        // no shell can be told such a name; it will say that there is no such file
        return path.as_ref().to_owned();
    };
    let quoted = shell_text::quote(path.replace('\\', "/").as_bytes());
    String::from_utf8_lossy(&quoted).into_owned().into()
}

pub(crate) const PATH_OF_NOBODY: &str = r"C:\Windows\System32;C:\Windows";

/// What `PATH` ends with after what the daemon inherited: the programs of the installation.
pub(crate) fn path_extra() -> Vec<PathBuf> {
    let root = install_root().map(Path::new);
    root.iter().map(|root| root.join(r"usr\bin")).collect()
}

/// A path in the one form in which plugins get it: `C:\Program Files\Netdata\tmp\netdata`. Plugins of one agent find each
/// other by the text of `NETDATA_RUN_DIR`, so the daemon has to use this form of it too.
pub fn native_path(path: &Path) -> PathBuf {
    path.to_str()
        .map_or_else(|| path.to_owned(), |path| rules::paths::native(path).into())
}

/// Changes the variables of plugins where this system differs.
pub(crate) fn adapt_variables(variables: &mut Vec<(String, OsString)>) {
    // `:/etc/localtime` is a file of Unix; here it would be read as the name of a zone that has the time of UTC
    variables.retain(|(name, value)| name != "TZ" || !value.as_encoded_bytes().starts_with(b":"));
    // the Go plugins read it, to understand `/etc/netdata` and the like in files of users
    if let Some(root) = install_root() {
        variables.push((INSTALL_ROOT_VARIABLE.to_owned(), root.into()));
    }
}
