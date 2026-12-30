// SPDX-License-Identifier: GPL-3.0-or-later
//! Starting children, waiting for them and stopping them.

use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::sys::wait::{Id, WaitPidFlag, WaitStatus, waitid};
use nix::unistd::Pid;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::net::unix::pipe;
use tokio::signal::unix::{Signal as Exits, SignalKind, signal};
use tokio::sync::watch;

use crate::keeper::Keeper;
use crate::spawn::{Command, Started};
use crate::stderr::{self, StderrLimits, StderrLog};
use crate::stdin::Stdin;
use crate::sys;

struct Shared {
    keeper: Keeper,
    log: Arc<dyn StderrLog>,
    limits: StderrLimits,
}

/// Starts children. Clones share it. When the last clone and the last child are gone, the keeper ends.
#[derive(Clone)]
pub struct Spawner(Arc<Shared>);

impl Spawner {
    /// `log` receives what children with [`Stderr::Log`](crate::Stderr::Log) write to stderr.
    pub fn new(log: Arc<dyn StderrLog>, limits: StderrLimits) -> io::Result<Self> {
        Ok(Self(Arc::new(Shared {
            keeper: Keeper::start()?,
            log,
            limits,
        })))
    }

    #[cfg(test)]
    pub(crate) fn keeper_pid(&self) -> Option<Pid> {
        self.0.keeper.pid()
    }

    #[cfg(test)]
    pub(crate) fn keeper_groups(&self) -> usize {
        self.0.keeper.groups()
    }

    /// Starts a command. Must be called inside a tokio runtime.
    pub fn spawn(&self, command: &Command) -> io::Result<Child> {
        // subscribed before the child exists, so that its exit cannot be missed
        let exits = signal(SignalKind::child())?;
        let started = command.start()?;
        self.adopt(command.keeps_background, started, exits)
    }

    /// Takes over a process that has just started.
    fn adopt(&self, keeps_background: bool, started: Started, exits: Exits) -> io::Result<Child> {
        let process = Arc::new(Process {
            pid: started.pid,
            state: Mutex::new(State {
                reaped: false,
                sent: Sent::Nothing,
            }),
            spawner: self.clone(),
            keeps_background,
        });
        self.0.keeper.add(started.pid);
        // from here the guard ends the group if the child is dropped
        let guard = Guard(process.clone());
        let pipes = (|| -> io::Result<_> {
            let stdin = started.stdin.map(Stdin::new).transpose()?;
            let stdout = started
                .stdout
                .map(pipe::Receiver::from_owned_fd)
                .transpose()?;
            let stderr = match started.stderr {
                Some((name, fd)) => Some((name, pipe::Receiver::from_owned_fd(fd)?)),
                None => None,
            };
            Ok((stdin, stdout, stderr))
        })();
        let (stdin, stdout, stderr) = match pipes {
            Ok(pipes) => pipes,
            Err(e) => {
                // killed, and reaped as any other child, which also takes its group from the keeper
                drop(guard);
                tokio::spawn(process.reaped(exits));
                return Err(e);
            }
        };

        let (ended, watched) = watch::channel(None);
        let forward = stderr.map(|(name, pipe)| {
            stderr::forward(pipe, name, started.pid, self.0.log.clone(), self.0.limits)
        });
        tokio::spawn(async move {
            let Some(end) = process.reaped(exits).await else {
                return;
            };
            // the last lines of the child are logged before its end is reported
            if let Some(forward) = forward {
                forward.finish().await;
            }
            ended.send_replace(Some(end));
        });

        Ok(Child {
            stdin,
            stdout,
            ended: watched,
            guard,
        })
    }
}

/// The strongest signal that was sent to a child from here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sent {
    #[default]
    Nothing,
    Term,
    Kill,
}

/// How a child ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended {
    /// `None` when it could not be learned: the child survived SIGKILL, or somebody else reaped it.
    pub status: Option<ExitStatus>,
    pub sent: Sent,
}

impl Ended {
    pub fn success(&self) -> bool {
        self.status.is_some_and(|s| s.success())
    }
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(status) => status.fmt(f),
            None => f.write_str("unknown exit status"),
        }
    }
}

struct State {
    reaped: bool,
    sent: Sent,
}

/// A child as long as it may be signalled. Signals and reaping share a lock: a reaped pid can name another process.
struct Process {
    pid: Pid,
    state: Mutex<State>,
    spawner: Spawner,
    keeps_background: bool,
}

impl Process {
    fn signal(&self, signal: Signal) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.reaped {
            return false;
        }
        if let Err(e) = killpg(self.pid, signal) {
            // EPERM: a setuid helper that the daemon may not signal
            tracing::error!(
                "cannot send {signal} to process group {}: {}",
                self.pid,
                e.desc()
            );
            return false;
        }
        state.sent = state.sent.max(match signal {
            Signal::SIGTERM => Sent::Term,
            Signal::SIGKILL => Sent::Kill,
            _ => Sent::Nothing,
        });
        true
    }

    fn has_exited(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.reaped
    }

    /// Waits for the exit and reaps it. `None` when the runtime is shutting down.
    async fn reaped(self: Arc<Self>, mut exits: Exits) -> Option<Ended> {
        loop {
            if let Some(end) = self.try_reap() {
                return Some(end);
            }
            exits.recv().await?;
        }
    }

    fn try_reap(&self) -> Option<Ended> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let peek = WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT;
        // an exit status that nix cannot name is an error here, and still an exit
        if matches!(waitid(Id::Pid(self.pid), peek), Ok(WaitStatus::StillAlive)) {
            return None;
        }
        // The group goes with its leader, while the zombie still keeps the group id from being reused. Whatever
        // the child left behind would otherwise live on and hold its pipes.
        if !self.keeps_background || state.sent > Sent::Nothing {
            let _ = killpg(self.pid, Signal::SIGKILL);
        }
        let status = sys::reap(self.pid).ok().map(ExitStatus::from_raw);
        state.reaped = true;
        self.spawner.0.keeper.remove(self.pid);
        Some(Ended {
            status,
            sent: state.sent,
        })
    }
}

/// Kills the group of a child that is dropped before it ended.
struct Guard(Arc<Process>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.signal(Signal::SIGKILL);
    }
}

/// How long [`Child::stop`] waits at each step.
#[derive(Clone, Copy, Debug)]
pub struct Grace {
    /// After the end of stdin, before SIGTERM.
    pub eof: Duration,
    /// After SIGTERM, before SIGKILL, and after SIGKILL.
    pub term: Duration,
}

impl Default for Grace {
    /// What C gives a plugin.
    fn default() -> Self {
        Self {
            eof: Duration::from_secs(3),
            term: Duration::from_secs(2),
        }
    }
}

/// A running child. Dropping it kills its process group.
pub struct Child {
    /// Present when the command asked for a pipe.
    pub stdin: Option<Stdin>,
    /// Present when the command asked for a pipe.
    pub stdout: Option<pipe::Receiver>,
    ended: watch::Receiver<Option<Ended>>,
    guard: Guard,
}

impl Child {
    /// The process id, which is also the id of its process group.
    pub fn id(&self) -> u32 {
        self.guard.0.pid.as_raw().unsigned_abs()
    }

    /// Whether it has been reaped, which can be before [`Child::wait`] tells.
    pub(crate) fn has_exited(&self) -> bool {
        self.guard.0.has_exited()
    }

    /// Signals the whole group. False when the child has been reaped or may not be signalled.
    pub(crate) fn signal(&self, signal: Signal) -> bool {
        self.guard.0.signal(signal)
    }

    /// Waits for the child to exit by itself. What is left of its group is killed then, unless the command
    /// [keeps it](Command::keep_background). Cancel safe.
    pub async fn wait(&mut self) -> Ended {
        match self.ended.wait_for(Option::is_some).await.as_deref() {
            Ok(Some(ended)) => *ended,
            // the runtime is shutting down
            _ => Ended {
                status: None,
                sent: Sent::Nothing,
            },
        }
    }

    /// Ends the child as C ends a plugin: end of stdin, SIGTERM to the group, SIGKILL to the group, with `grace`
    /// between them. Output that is still in `stdout` is read and discarded, so that a child can finish writing.
    pub async fn stop(mut self, grace: Grace) -> Ended {
        if let Some(stdin) = self.stdin.take() {
            stdin.close().await;
        }
        let stdout = self.stdout.take();
        let mut drain = std::pin::pin!(discard(stdout));
        let steps = [
            (None, grace.eof),
            (Some(Signal::SIGTERM), grace.term),
            (Some(Signal::SIGKILL), grace.term),
        ];
        for (send, wait) in steps {
            if let Some(signal) = send {
                self.signal(signal);
            }
            let ended = tokio::time::timeout(wait, async {
                tokio::select! {
                    ended = self.wait() => ended,
                    // never completes: it only keeps the pipe empty while the child is awaited
                    () = &mut drain => std::future::pending().await,
                }
            });
            if let Ok(ended) = ended.await {
                return ended;
            }
        }
        tracing::error!("process {} did not end after SIGKILL", self.id());
        Ended {
            status: None,
            sent: Sent::Kill,
        }
    }
}

/// Reads to the end and then never completes.
async fn discard(source: Option<impl AsyncRead + Unpin>) {
    if let Some(mut source) = source {
        let mut buffer = [0; 4096];
        while matches!(source.read(&mut buffer).await, Ok(n) if n > 0) {}
    }
    std::future::pending::<()>().await;
}

#[cfg(test)]
mod tests;
