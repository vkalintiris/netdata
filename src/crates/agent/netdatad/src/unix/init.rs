// SPDX-License-Identifier: GPL-3.0-or-later
//! The first process of a container.
//!
//! The kernel gives it every process whose parent ended, and only it can clear them away when they end. The daemon cannot do
//! that beside its own children: `waitpid()` for any child would take the status of those that somebody waits for. So the
//! daemon runs in a child, and the first process does nothing else. C has no such process: there they stay zombies.
//!
//! It also makes a deadly signal deadly: the kernel ignores those that the first process sends to itself.

use nix::errno::Errno;
use nix::sys::signal::{SigSet, SigmaskHow, Signal, kill};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{ForkResult, Pid};

use super::sys;

/// What the daemon handles.
const PASSED_ON: [Signal; 6] = [
    Signal::SIGHUP,
    Signal::SIGINT,
    Signal::SIGQUIT,
    Signal::SIGTERM,
    Signal::SIGUSR1,
    Signal::SIGUSR2,
];

/// Returns at once, unless this is the first process: then only the child returns that is to be the daemon.
pub fn stay_behind() {
    if std::process::id() != 1 {
        return;
    }
    // blocked before the child exists: one that arrives meanwhile waits for `watch()`
    let before = match SigSet::all().thread_swap_mask(SigmaskHow::SIG_SETMASK) {
        Ok(before) => before,
        Err(e) => {
            tracing::error!(
                "Cannot block signals: {e}. Processes without a parent will stay zombies."
            );
            return;
        }
    };
    match sys::fork() {
        Some(Ok(ForkResult::Parent { child })) => watch(child),
        Some(Ok(ForkResult::Child)) => {}
        Some(Err(e)) => {
            tracing::error!("Cannot fork: {e}. Processes without a parent will stay zombies.");
        }
        None => tracing::error!("There are threads: processes without a parent will stay zombies."),
    }
    if let Err(e) = before.thread_set_mask() {
        tracing::error!("Cannot unblock signals: {e}");
    }
}

/// Passes signals on to the daemon and clears away what ends, until the daemon does.
fn watch(daemon: Pid) -> ! {
    let all = SigSet::all();
    loop {
        // an error is a signal without a name
        match all.wait() {
            Ok(Signal::SIGCHLD) => {
                if let Some(code) = clear_away(daemon) {
                    sys::exit_now(code);
                }
            }
            Ok(signal) if PASSED_ON.contains(&signal) => {
                // it ended, and SIGCHLD comes next
                let _ = kill(daemon, signal);
            }
            _ => {}
        }
    }
}

/// The exit code of the daemon, when it is among those that ended.
fn clear_away(daemon: Pid) -> Option<i32> {
    loop {
        match waitpid(None, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::Exited(pid, code)) if pid == daemon => return Some(code),
            // as a shell says it
            Ok(WaitStatus::Signaled(pid, signal, _)) if pid == daemon => {
                return Some(128 + signal as i32);
            }
            Ok(WaitStatus::StillAlive) => return None,
            Ok(_) | Err(Errno::EINTR) => {}
            Err(_) => return Some(1),
        }
    }
}
