// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Linux, FreeBSD and macOS; `windows.rs` has the same names.
#![allow(unsafe_code)]

use std::{
    ffi::OsString,
    fs::File,
    io,
    os::{fd::AsFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use nd_collect_framework::Stop;
use nix::sys::{
    signal::{SigHandler, SigSet, Signal, signal},
    stat::{Mode, umask},
};

pub(crate) use nd_sys::unix::has_rights_of_its_file as is_privileged;

/// Where a program of the operating system is, for a plugin whose caller must not decide it.
pub(crate) const SAFE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Removes the environment, closes what the caller left open besides stdin, stdout and stderr, and has children waited for
/// also when the caller ignores its own. With rights that the caller does not have, the working directory and the mode of new
/// files are not those of the caller either.
///
/// Refused when the process has other threads already. It must be the first thing the program does.
pub(crate) fn leave_nothing_of_the_caller(is_privileged: bool) -> io::Result<()> {
    nd_sys::unix::clear_environment()?;
    // SAFETY: there is no other thread, and the program has not opened anything: this is the first thing it does.
    unsafe { nd_sys::unix::close_from(3) };
    // SAFETY: no handler is set.
    unsafe { signal(Signal::SIGCHLD, SigHandler::SigDfl) }?;
    if is_privileged {
        std::env::set_current_dir("/")?;
        umask(Mode::S_IRWXG | Mode::S_IRWXO);
    }
    Ok(())
}

/// The stdout of the program. From now on the descriptor of stdout is stderr, so that nothing that a library prints gets
/// between the lines of the protocol.
pub(crate) fn take_stdout() -> io::Result<File> {
    let stdout = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    nix::unistd::dup2_stdout(io::stderr())?;
    Ok(stdout)
}

pub(crate) fn take_stdin() -> io::Result<File> {
    Ok(File::from(io::stdin().as_fd().try_clone_to_owned()?))
}

/// Whether the end of stdin ends a program without Functions. The daemon has signals to end it, and somebody may run it by
/// hand with nothing to read.
pub(crate) fn end_of_input_stops(_: &File) -> bool {
    false
}

/// Has a thread of its own wait for the signals to end. Called before any other thread starts: those inherit that the
/// signals are blocked. Programs that the plugin starts do not, the standard library sees to that.
pub(crate) fn stop_at_signals(stop: &Arc<Stop>) -> io::Result<()> {
    let signals = SigSet::from_iter([Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP]);
    signals.thread_block()?;
    let stop = stop.clone();
    std::thread::Builder::new()
        .name("SIGNALS".into())
        .spawn(move || {
            if let Ok(signal) = signals.wait() {
                tracing::info!("ending because of {signal}");
                stop.set();
            }
        })?;
    Ok(())
}

/// Whether stderr is the stream of the journal that `JOURNAL_STREAM` names.
pub(crate) fn stderr_is_journal(stream: Option<&str>) -> bool {
    let Some(stream) = stream else {
        return false;
    };
    let stderr = io::stderr().as_fd().try_clone_to_owned();
    let meta = stderr.and_then(|fd| File::from(fd).metadata());
    meta.is_ok_and(|meta| stream == format!("{}:{}", meta.dev(), meta.ino()))
}

/// A directory of the build, which is where it says.
pub(crate) fn build_dir(path: PathBuf) -> PathBuf {
    path
}

/// Whether nobody but root can change a directory, and what is on the way to it.
pub(crate) fn only_root_changes(directory: &Path) -> bool {
    nd_sys::unix::open_directory_of_root(directory).is_some()
        && !directory.ancestors().any(may_have_hidden_rights)
}

/// Whether others may change a directory although its mode says no. On Linux the mode tells it.
#[cfg(target_os = "linux")]
fn may_have_hidden_rights(_: &Path) -> bool {
    false
}

/// `open_directory_of_root` has looked at the access lists of all of them.
#[cfg(target_os = "macos")]
fn may_have_hidden_rights(_: &Path) -> bool {
    false
}

/// An NFSv4 access control list, as on ZFS, can say more than the mode.
#[cfg(target_os = "freebsd")]
fn may_have_hidden_rights(directory: &Path) -> bool {
    exec_helpers::sys::has_nfs4_acl(directory).unwrap_or(true)
}

/// What programs get that the plugin starts, besides what the daemon said. They have no other environment.
pub(crate) fn add_for_children(all: &mut Vec<(String, OsString)>, path: Option<&str>) {
    all.push(("LC_ALL".into(), "C".into()));
    all.push(("PATH".into(), path.unwrap_or(SAFE_PATH).into()));
}
