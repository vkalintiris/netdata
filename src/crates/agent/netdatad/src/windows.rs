// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon does in the way of Windows; `unix.rs` has the same names.
//!
//! One program is the service and what somebody runs at a prompt: the service manager says which. Neither goes to the
//! background or changes its user, so much of what a start does on Unix is nothing here.

mod channel;
mod machine;
mod requests;
mod service;

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nd_config::Config;
use nd_config::sections::directories::Directories;
use nd_files::Links;
use nd_status_file::{CrashWriter, ExitReason, ExitTracker, Locations, windows as crashes};
use windows_sys::Win32::Foundation::ERROR_PROCESS_ABORTED;
use windows_sys::Win32::Networking::WinSock::WSAEADDRINUSE;
use windows_sys::Win32::System::Diagnostics::Debug::{
    GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};

use crate::daemon::Phase;
use crate::settings;
use crate::start::Becoming;

pub use channel::{Channel, Client};
pub use machine::{disk_space, is_stopping, runtime_facts, startup_facts};
pub use requests::{Requests, time_to_stop};
pub use service::main;

/// The daemon never runs in a pod here.
pub const HAS_KUBERNETES: bool = false;

/// The allocator of Windows has no such options as that of glibc.
pub const HAS_MALLOC_OPTIONS: bool = false;
pub const HAS_MALLOPT: bool = false;

/// Windows has no option for merging equal pages.
pub const HAS_KSM: bool = false;

/// Errors that Windows shows in a box, such as a plugin whose DLL is missing, become errors of the calls: nobody sees the
/// box of a service, and the process would wait for an answer. Children inherit this. How a crash is handled stays.
pub fn begin(_: &[String]) {
    // SAFETY: always safe to call
    unsafe { SetErrorMode(GetErrorMode() | SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX) };
}

/// Once it is known that this is to be the daemon: a Ctrl-C during the start is kept for its end.
pub fn prepare_process(_: Vec<String>, _: bool) {
    requests::prepare();
}

/// Nothing reads it, and a console stops nobody over it.
pub fn close_stdin() {}

pub fn tell(phase: Phase) {
    match phase {
        Phase::Starting => service::report(|progress| progress.step()),
        Phase::Ready => service::report(|progress| progress.ready()),
        Phase::Stopping(limit) => service::report(|progress| progress.stopping(limit)),
    }
}

/// There are no numbers for users.
pub fn runs_as(user: Option<u32>) -> u32 {
    user.unwrap_or(0)
}

/// Who started the process stays its user.
pub struct Account;

impl Account {
    pub fn find(_name: &str) -> Self {
        Self
    }

    pub fn uid(&self) -> Option<u32> {
        None
    }

    /// Nobody else can put links into the directories: see [`restrict`].
    pub fn check_links(&self, _: &Directories, _run_dir: &Path, _others: &[PathBuf]) {}
}

/// Keeps ordinary users away from the directories with secrets, which those below the install directory can read otherwise,
/// also when the agent of C or an installer made them.
pub fn restrict(directories: &Directories) {
    for path in [&directories.lib, &directories.config] {
        if let Err(e) = nd_sys::windows::make_private(path) {
            tracing::error!(
                "Every user of this machine may be able to read the secrets in '{}': cannot restrict it: {e}",
                path.display()
            );
        }
    }
}

/// The levels of Unix become the priority classes of Windows. There are no scheduling policies: `idle` is the lowest class,
/// all others go by the nice level, as where Unix refuses one.
fn set_priority(config: &Config) {
    const LOWEST: i64 = 19;
    let level = match settings::global::scheduling_policy(config).as_str() {
        "keep" | "none" => return,
        "idle" => LOWEST,
        _ => settings::global::nice_level(config),
    };
    let level = i32::try_from(level).unwrap_or(0);
    if let Err(e) = nd_sys::set_nice_level(level) {
        tracing::error!("Cannot set the priority class for the nice level {level}: {e}");
    }
}

/// The process is in the background as a service, and in the foreground at a prompt, whatever the options say.
pub fn become_daemon(_: Account, daemon: &Becoming<'_>) {
    if let Some(path) = daemon.pid_file {
        daemon.status.startup_step("become daemon - write pid");
        match fs::write(path, format!("{}\n", std::process::id())) {
            Ok(()) => daemon.leftovers.add(path),
            Err(e) => tracing::error!("Failed to write pidfile '{}': {e}", path.display()),
        }
    }
    daemon.status.startup_step("become daemon - sched");
    set_priority(&daemon.settings.config);
}

pub fn work_as(_name: &str, _dir: &Path) -> Result<(), String> {
    Ok(())
}

pub fn home_of_user() -> Option<PathBuf> {
    std::env::home_dir()
}

/// Windows has no such limit.
pub fn raise_open_files() {}

/// New files get their access from the directory that they are in.
pub fn with_open_modes<T>(make: impl FnOnce() -> T) -> T {
    make()
}

/// Changes the environment of the daemon, which Windows allows at any time.
pub fn set_environment(name: &str, value: &OsStr) -> bool {
    // SAFETY: always safe on Windows, as the standard library says
    unsafe { std::env::set_var(name, value) };
    true
}

/// Ends the process at once, after a stop that was asked for.
pub fn exit_now(code: i32) -> ! {
    nd_log::flush();
    service::stopped(0);
    nd_sys::exit_now(code)
}

/// Ends the process after a fatal error. The service manager shows the reason to who starts the service, and starts it again.
pub fn fail(reason: ExitReason) -> ! {
    nd_log::flush();
    service::stopped(if reason | ExitReason::ALREADY_RUNNING == reason {
        WSAEADDRINUSE.cast_unsigned()
    } else {
        ERROR_PROCESS_ABORTED
    });
    nd_sys::exit_now(1)
}

/// Ends a stop that hangs. The caller made the record of it. Somebody wanted the stop, so for the service manager it is one,
/// or it would start the service again.
pub fn abort() -> ! {
    nd_log::flush();
    service::stopped(0);
    nd_sys::exit_now(1)
}

/// Windows tells of a crash itself, in its event log.
pub fn log_crashes_to(_: Option<&Path>) {}

pub fn watch_crashes(writer: Arc<CrashWriter>, exit: Arc<ExitTracker>) -> io::Result<()> {
    crashes::watch_crashes(writer, move |crash| {
        exit.add(crash.reason);
        // the lines before a crash are those that explain it
        nd_log::flush();
    })
}

/// After the log of a panic: what nothing can unwind would end the process without a record.
pub fn after_panic(panic: &PanicHookInfo<'_>) {
    if crashes::ends_in_abort(panic) {
        crashes::abort();
    }
}

/// Nothing is copied here, so there may be threads.
pub fn apart(work: impl FnOnce() -> bool) -> bool {
    work()
}

/// A mode without rights for others means a directory of secrets.
pub fn make_directory(dir: &Path, mode: u32) -> io::Result<()> {
    if mode & 0o007 == 0 {
        nd_files::create_private_dir(dir, mode)
    } else {
        fs::create_dir(dir)
    }
}

pub fn is_usable(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok()
}

/// Opens the file of a lock, or makes it. No link is followed.
pub fn open_lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    nd_files::open_regular(path, &options, Links::Refused)
}

/// Where the status file is, and its copies.
pub fn status_locations(lib: &Path, cache: &Path, _user: Option<u32>) -> Locations {
    let root = nd_sys::windows::install_root().unwrap_or(r"C:\");
    Locations::new(lib, cache, Path::new(root))
}

/// The arguments of this process, without its name.
fn own_arguments() -> Vec<OsString> {
    std::env::args_os().skip(1).collect()
}
