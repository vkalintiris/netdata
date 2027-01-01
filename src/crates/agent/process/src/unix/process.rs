// SPDX-License-Identifier: GPL-3.0-or-later
//! A child and its process group.

use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::signal::unix::{Signal as Exits, SignalKind, signal};

use super::{descriptors, keeper::Keeper, spawn};
use crate::child::{Ended, Sent, Started};
use crate::command::Command;

struct State {
    reaped: bool,
    sent: Sent,
}

/// A child as long as it may be signalled. Signals and reaping share a lock: a reaped pid can name another process.
pub(crate) struct Process {
    pid: Pid,
    state: Mutex<State>,
    keeper: Arc<Keeper>,
    keeps_background: bool,
    /// Subscribed before the child existed, so that its exit cannot be missed.
    exits: tokio::sync::Mutex<Exits>,
}

/// Starts a command in a group of its own, and tells the keeper.
pub(crate) fn start(command: &Command, keeper: &Arc<Keeper>) -> io::Result<Started> {
    let exits = signal(SignalKind::child())?;
    let spawned = spawn::spawn(command)?;
    keeper.add(spawned.pid);
    Ok(Started {
        process: Process {
            pid: spawned.pid,
            state: Mutex::new(State {
                reaped: false,
                sent: Sent::Nothing,
            }),
            keeper: keeper.clone(),
            keeps_background: command.keeps_background,
            exits: tokio::sync::Mutex::new(exits),
        },
        stdin: spawned.stdin,
        stdout: spawned.stdout,
        stderr: spawned.stderr,
    })
}

/// Here a start is quicker than handing it to another thread.
pub(crate) async fn start_aside(command: &Command, keeper: &Arc<Keeper>) -> io::Result<Started> {
    start(command, keeper)
}

impl Process {
    pub fn id(&self) -> u32 {
        self.pid.as_raw().unsigned_abs()
    }

    /// Signals the whole group. False when the child has been reaped or may not be signalled.
    pub fn end(&self, how: Sent) -> bool {
        let signal = match how {
            Sent::Nothing => return true,
            Sent::Term => Signal::SIGTERM,
            Sent::Kill => Signal::SIGKILL,
        };
        let mut state = nd_base::lock(&self.state);
        if state.reaped {
            return false;
        }
        // macOS refuses a group in which only the zombie of the child is left
        if let Err(e) = killpg(self.pid, signal)
            && !self.is_zombie()
        {
            // EPERM: a setuid helper that the daemon may not signal
            tracing::error!(
                "cannot send {signal} to process group {}: {}",
                self.pid,
                e.desc()
            );
            return false;
        }
        state.sent = state.sent.max(how);
        true
    }

    /// Whether it has been reaped.
    pub fn has_ended(&self) -> bool {
        nd_base::lock(&self.state).reaped
    }

    /// Waits for the exit and reaps it. `None` when the runtime is shutting down.
    pub async fn ended(&self) -> Option<Ended> {
        let mut exits = self.exits.lock().await;
        loop {
            if let Some(end) = self.try_reap() {
                return Some(end);
            }
            exits.recv().await?;
        }
    }

    /// Whether it has exited, and is not reaped yet.
    fn is_zombie(&self) -> bool {
        // an error is an exit too: there is no such child any more
        nd_sys::unix::has_exited(self.pid.as_raw()).unwrap_or(true)
    }

    fn try_reap(&self) -> Option<Ended> {
        let mut state = nd_base::lock(&self.state);
        if !self.is_zombie() {
            return None;
        }
        // The group goes with its leader, while the zombie still keeps the group id from being reused. Whatever
        // the child left behind would otherwise live on and hold its pipes.
        if !self.keeps_background || state.sent > Sent::Nothing {
            let _ = killpg(self.pid, Signal::SIGKILL);
        }
        let status = descriptors::reap(self.pid).ok().map(ExitStatus::from_raw);
        state.reaped = true;
        self.keeper.remove(self.pid);
        Some(Ended {
            status,
            sent: state.sent,
        })
    }
}
