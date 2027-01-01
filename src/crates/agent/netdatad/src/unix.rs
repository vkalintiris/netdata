// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon does in the way of Unix; `windows.rs` has the same names. The start and the stop that all systems
//! share call them from [`crate::start`] and [`crate::daemon`].

#[cfg(target_os = "macos")]
mod background;
mod channel;
#[cfg(test)]
mod crashes;
mod init;
mod logind;
mod machine;
mod privileges;
mod requests;
mod sys;

use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::panic::PanicHookInfo;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use nd_config::sections::directories::Directories;
use nd_status_file::{DiskSpace, ExitReason, Locations};
use nix::sys::signal::Signal;
use nix::unistd::{AccessFlags, access};
#[cfg(not(target_os = "macos"))]
use nix::{
    sys::wait::{WaitStatus, waitpid},
    unistd::ForkResult,
};

use crate::cmdline;
use crate::daemon::Phase;
use crate::shutdown::DEADLINE;

pub use channel::{Channel, Client};
pub use machine::{is_stopping, runtime_facts, startup_facts};
pub use privileges::{
    Account, become_daemon, home_of_user, raise_open_files, with_open_modes, work_as,
};
pub use requests::Requests;
pub use sys::{abort, exit_now, set_environment, watch_crashes};

/// The daemon can run in a pod, and a script asks for the labels of it.
pub const HAS_KUBERNETES: bool = true;

/// The options of the allocator of glibc are shown.
pub const HAS_MALLOC_OPTIONS: bool = true;

/// The daemon has an option for its own arenas too, as C does where there is `mallopt`.
pub const HAS_MALLOPT: bool = cfg!(not(target_os = "macos"));

/// The option for merging equal pages is shown, as C does where the headers of the system know of it.
pub const HAS_KSM: bool = cfg!(not(target_os = "macos"));

/// Runs the program, which gets its arguments.
pub fn main(run: fn(Vec<OsString>) -> u8) -> ExitCode {
    run(std::env::args_os().skip(1).collect()).into()
}

/// The first thing of all.
pub fn begin(arguments: &[String]) {
    if !cmdline::keeps_open_files(arguments) {
        sys::close_inherited_files(cmdline::open_configuration(arguments.to_vec()));
    }
    #[cfg(target_os = "macos")]
    background::begin();
}

/// Once it is known that this is to be the daemon: what the command line asks for instead ends on signals as every
/// program does.
pub fn prepare_process(arguments: Vec<String>, foreground: bool) {
    #[cfg(target_os = "macos")]
    if !foreground {
        background::start(arguments);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (arguments, foreground);
    if let Err(e) = sys::ignore(Signal::SIGPIPE) {
        tracing::error!("Cannot ignore SIGPIPE: {e}");
    }
    init::stay_behind();
    if let Err(e) = sys::survive_signals() {
        tracing::error!("Cannot handle signals: {e}");
    }
}

/// Reads the standard input from nowhere: a terminal must not be able to stop the daemon.
pub fn close_stdin() {
    let nothing = File::open("/dev/null");
    let done = nothing.and_then(|null| Ok(nix::unistd::dup2_stdin(&null)?));
    if let Err(e) = done {
        tracing::error!("Cannot replace the standard input by /dev/null: {e}");
    }
}

/// What a stop may take, whoever asked for it.
pub fn time_to_stop() -> Duration {
    DEADLINE
}

/// Ends the process after a fatal error. Its exit code says no more than that.
pub fn fail(_: ExitReason) -> ! {
    exit_now(1)
}

/// Nobody waits to hear how far the daemon is.
pub fn tell(_: Phase) {}

/// The id of the user that the daemon will run as, which [`Account::uid`] may not know.
pub fn runs_as(user: Option<u32>) -> u32 {
    user.unwrap_or_else(|| nix::unistd::geteuid().as_raw())
}

/// Where a crash is told of from now on. Root waits for [`become_daemon`], which checks the file.
pub fn log_crashes_to(file: Option<&Path>) {
    if !nix::unistd::geteuid().is_root() {
        sys::log_crashes_to(file);
    }
}

/// After the log of a panic: what nothing can unwind ends in a signal, whose handler does the rest.
pub fn after_panic(_: &PanicHookInfo<'_>) {}

/// Does `work` while the daemon must have no threads, in a child process that may have them. `false` also when that cannot
/// be.
///
/// On macOS a thread does it: the frameworks of Apple, which the network needs, do not work in such a child, and the daemon
/// copies itself no more when this is called (see `background`).
#[cfg(target_os = "macos")]
pub fn apart(work: impl FnOnce() -> bool + Send) -> bool {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().spawn_scoped(scope, work);
        thread.is_ok_and(|thread| thread.join().unwrap_or(false))
    })
}

/// Does `work` while the daemon must have no threads, in a child process that may have them. `false` also when that cannot
/// be.
#[cfg(not(target_os = "macos"))]
pub fn apart(work: impl FnOnce() -> bool) -> bool {
    match sys::fork() {
        Some(Ok(ForkResult::Child)) => exit_now(i32::from(!work())),
        Some(Ok(ForkResult::Parent { child })) => {
            matches!(waitpid(child, None), Ok(WaitStatus::Exited(_, 0)))
        }
        Some(Err(e)) => {
            tracing::warn!("Cannot start a process: {e}");
            false
        }
        None => false,
    }
}

/// The modes of the files with secrets keep other users out.
pub fn restrict(_: &Directories) {}

pub fn make_directory(dir: &Path, mode: u32) -> io::Result<()> {
    DirBuilder::new().mode(mode).create(dir)
}

pub fn is_usable(dir: &Path) -> bool {
    dir.is_dir() && access(dir, AccessFlags::R_OK | AccessFlags::X_OK).is_ok()
}

/// Opens the file of a lock, or makes it. The directory belongs to the user of the daemon, and this can be root: no link is
/// followed.
pub fn open_lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    nd_sys::unix::open_shared(|| options.open(path))
}

pub fn disk_space(dir: &Path) -> Option<DiskSpace> {
    let found = nd_sys::unix::space(dir).ok()?;
    Some(DiskSpace {
        total: found.total,
        free: found.available,
        inodes_total: found.files,
        inodes_free: found.files_available,
        read_only: found.read_only,
    })
}

/// Where the status file is, and its copies.
pub fn status_locations(lib: &Path, cache: &Path, user: Option<u32>) -> Locations {
    Locations::new(lib, cache, runs_as(user))
}
