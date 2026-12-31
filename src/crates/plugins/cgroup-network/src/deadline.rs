// SPDX-License-Identifier: GPL-3.0-or-later
//! Ends this program and its helper when they take too long. The daemon cannot do it: it may not kill a process of
//! root.

use std::{sync::Mutex, sync::PoisonError, thread, time::Duration};

use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};

/// Well above what the daemon waits, which is 122 seconds by default.
pub const LIMIT: Duration = Duration::from_secs(300);

/// The process group of the helper, while the helper is not reaped, so that the number is still its own.
static HELPER: Mutex<Option<Pid>> = Mutex::new(None);

pub fn set_helper(group: Option<Pid>) {
    *HELPER.lock().unwrap_or_else(PoisonError::into_inner) = group;
}

/// Kills the helper and everything it started.
pub fn kill_helper() {
    let helper = HELPER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(group) = *helper {
        let _ = killpg(group, Signal::SIGKILL);
    }
}

/// A thread of its own: the main one may be stuck in a read that never returns.
pub fn start(limit: Duration) -> std::io::Result<()> {
    thread::Builder::new().spawn(move || {
        thread::sleep(limit);
        kill_helper();
        tracing::error!(source = "collector", "it took too long; giving up");
        nd_sys::exit_now(1);
    })?;
    Ok(())
}
