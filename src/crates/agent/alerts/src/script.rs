// SPDX-License-Identifier: GPL-3.0-or-later
//! The processes that tell people of alerts: the notification script, run by the shell.

use nd_process::{Command, Grace, Signal, Spawner, Stderr};
use std::{
    ffi::OsString,
    os::unix::{ffi::OsStringExt, process::ExitStatusExt},
    process::ExitStatus,
    time::Duration,
};
use tokio::{runtime::Handle, sync::oneshot};

/// What a script that was stopped, or that nobody could wait for, is stored with.
pub const STOPPED: i32 = 128;
/// A script that is stopped gets this long after SIGTERM.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// Starts scripts.
pub trait Scripts {
    /// Has the shell run a line. None if that did not work, which is in the log then.
    fn start(&self, line: Vec<u8>) -> Option<Box<dyn Script>>;
}

/// A script that was started. Dropping it stops the script, and does not wait for that.
pub trait Script: Send {
    /// The exit code, once it ended, as [`code_of`] reads it. It does not wait.
    fn result(&mut self) -> Option<i32>;
}

/// The scripts as processes of the daemon.
pub struct Processes {
    spawner: Spawner,
    runtime: Handle,
    environment: Vec<(String, OsString)>,
}

impl Processes {
    /// `environment`: what the scripts get besides that of the daemon, see `nd_process::PluginEnv`. The runtime must
    /// have more than the thread of the rules.
    pub fn new(spawner: Spawner, runtime: Handle, environment: Vec<(String, OsString)>) -> Self {
        Self {
            spawner,
            runtime,
            environment,
        }
    }
}

struct Running {
    ended: oneshot::Receiver<i32>,
    /// Dropped with the script, and then it is stopped.
    _stop: oneshot::Sender<()>,
}

/// As for the alerts of `health.d`, and as C stores it: a script that ends on SIGTERM or on a closed pipe has not failed.
fn code_of(status: Option<ExitStatus>) -> i32 {
    const NEITHER: i32 = -1;
    let Some(status) = status else {
        return STOPPED;
    };
    match status.signal() {
        Some(signal) if [Signal::SIGTERM as i32, Signal::SIGPIPE as i32].contains(&signal) => 0,
        Some(_) => NEITHER,
        None => status.code().unwrap_or(NEITHER),
    }
}

impl Script for Running {
    fn result(&mut self) -> Option<i32> {
        match self.ended.try_recv() {
            Ok(code) => Some(code),
            Err(oneshot::error::TryRecvError::Empty) => None,
            // the runtime ends
            Err(oneshot::error::TryRecvError::Closed) => Some(STOPPED),
        }
    }
}

impl Scripts for Processes {
    fn start(&self, line: Vec<u8>) -> Option<Box<dyn Script>> {
        let mut command = Command::shell(OsString::from_vec(line));
        command
            .envs(self.environment.iter().map(|(name, value)| (name, value)))
            .stderr(Stderr::Log("alarm-notify".into()))
            // what a script of the user leaves in the background sends the message
            .keep_background();
        let _runtime = self.runtime.enter();
        let mut child = match self.spawner.spawn(&command) {
            Ok(child) => child,
            Err(error) => {
                tracing::error!(source = "health", "cannot start a script: {error}");
                return None;
            }
        };
        let (tell, ended) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        self.runtime.spawn(async move {
            tokio::select! {
                ended = child.wait() => {
                    let _ = tell.send(code_of(ended.status));
                }
                _ = stopped => {
                    child.stop(Grace { eof: Duration::ZERO, term: TERM_GRACE }).await;
                }
            }
        });
        Some(Box::new(Running { ended, _stop: stop }))
    }
}
