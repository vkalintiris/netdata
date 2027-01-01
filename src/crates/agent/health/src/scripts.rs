// SPDX-License-Identifier: GPL-3.0-or-later
//! The processes that tell people of alerts.

use std::ffi::OsString;
use std::io;
use std::time::Duration;

use nd_process::{Command, Exit, Grace, Spawner, Stderr, Stdout};
use netdata_health_engine::message::script_of;
use tokio::runtime::Handle;
use tokio::sync::oneshot;

/// What a script that was stopped, or that nobody could wait for, is stored with.
pub const STOPPED: i32 = 128;

/// What a shell ends with when it cannot find the program. Windows starts some scripts without one.
const NOT_FOUND: i32 = 127;

/// How long a script has to end after its signal.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// Starts the scripts. Tests have one that only writes down the lines.
pub trait Scripts: Send + Sync {
    /// Has the shell run a line. `None` if that did not work, but may the next time; the log
    /// has the reason.
    fn start(&self, line: &[u8]) -> Option<Box<dyn Script>>;
}

/// A script that was started. Dropping it stops the script, and does not wait for that.
pub trait Script: Send {
    fn id(&self) -> Option<u32>;

    /// The exit code, once it ended. It does not wait.
    fn result(&mut self) -> Option<i32>;
}

/// The scripts as processes of the daemon.
pub struct Processes {
    spawner: Spawner,
    runtime: Handle,
    environment: Vec<(String, OsString)>,
}

impl Processes {
    /// `environment`: what the scripts get besides that of the daemon, see [`nd_process::PluginEnv`]. The runtime must have
    /// threads of its own.
    pub fn new(spawner: Spawner, runtime: Handle, environment: Vec<(String, OsString)>) -> Self {
        Self {
            spawner,
            runtime,
            environment,
        }
    }
}

struct Running {
    id: u32,
    ended: oneshot::Receiver<i32>,
    /// Dropped with the script, and then it is stopped.
    _stop: oneshot::Sender<()>,
}

/// As C stores it: a script that ends on SIGTERM or on a closed pipe has not failed. Windows has no signals: there one
/// that somebody stopped on purpose counts as that.
fn code_of(exit: Exit) -> i32 {
    const NEITHER: i32 = -1;
    match exit {
        Exit::Code(code) => code,
        Exit::Stopped => 0,
        Exit::Killed | Exit::Crashed => NEITHER,
        Exit::Unknown => STOPPED,
    }
}

/// Whether another try would fail too: there is no such program, or nobody can start it with this line.
fn is_hopeless(error: &io::Error) -> bool {
    use io::ErrorKind::{InvalidFilename, InvalidInput, NotFound, PermissionDenied};
    matches!(
        error.kind(),
        InvalidFilename | InvalidInput | NotFound | PermissionDenied
    )
}

/// A script that never ran.
struct NotStarted;

impl Script for NotStarted {
    fn id(&self) -> Option<u32> {
        None
    }

    fn result(&mut self) -> Option<i32> {
        Some(NOT_FOUND)
    }
}

impl Script for Running {
    fn id(&self) -> Option<u32> {
        Some(self.id)
    }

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
    fn start(&self, line: &[u8]) -> Option<Box<dyn Script>> {
        let mut command = Command::shell(crate::system::line(line));
        command
            .envs(self.environment.iter().map(|(name, value)| (name, value)))
            .stdout(Stdout::Null)
            .stderr(Stderr::Log("alarm-notify".into()))
            // what a script of the user leaves in the background sends the message
            .keep_background();
        let _runtime = self.runtime.enter();
        let mut child = match self.spawner.spawn(&command) {
            Ok(child) => child,
            Err(error) => {
                tracing::error!("HEALTH: cannot start {}: {error}", script_of(line));
                return is_hopeless(&error).then(|| Box::new(NotStarted) as Box<dyn Script>);
            }
        };
        let id = child.id();
        let (tell, ended) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        self.runtime.spawn(async move {
            tokio::select! {
                ended = child.wait() => {
                    // nobody may wait for it any more
                    let _ = tell.send(code_of(ended.exit()));
                }
                _ = stopped => {
                    child.stop(Grace { eof: Duration::ZERO, term: TERM_GRACE }).await;
                }
            }
        });
        Some(Box::new(Running {
            id,
            ended,
            _stop: stop,
        }))
    }
}
