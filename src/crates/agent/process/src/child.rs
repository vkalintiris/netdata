// SPDX-License-Identifier: GPL-3.0-or-later
//! Starting children, waiting for them and stopping them.

use std::io;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::sync::watch;

use crate::command::Command;
use crate::stderr::{self, StderrLimits, StderrLog};
use crate::stdin::Stdin;
use crate::system::{self, Guardian, Process, ReadPipe};

struct Shared {
    guardian: Arc<Guardian>,
    log: Arc<dyn StderrLog>,
    limits: StderrLimits,
}

/// Starts children. Clones share it. What keeps children from outliving the daemon ends with the last clone and the last
/// child.
#[derive(Clone)]
pub struct Spawner(Arc<Shared>);

/// A process that has just started, and our ends of its pipes.
pub(crate) struct Started {
    pub(crate) process: Process,
    pub(crate) stdin: Option<system::End>,
    pub(crate) stdout: Option<system::End>,
    /// With the name for the log.
    pub(crate) stderr: Option<(String, system::End)>,
}

impl Spawner {
    /// `log` receives what children with [`Stderr::Log`](crate::Stderr::Log) write to stderr.
    pub fn new(log: Arc<dyn StderrLog>, limits: StderrLimits) -> io::Result<Self> {
        Ok(Self(Arc::new(Shared {
            guardian: Arc::new(Guardian::start()?),
            log,
            limits,
        })))
    }

    #[cfg(all(test, unix))]
    pub(crate) fn guardian(&self) -> &Arc<Guardian> {
        &self.0.guardian
    }

    /// Starts a command. Must be called inside a tokio runtime, but not by its tasks: on Windows the caller waits while a
    /// virus scanner looks at the program.
    pub fn spawn(&self, command: &Command) -> io::Result<Child> {
        self.adopt(system::start(command, &self.0.guardian)?)
    }

    /// [`Spawner::spawn`] for tasks, which holds up no other. A child whose start nobody awaits any more is ended.
    pub async fn start(&self, command: &Command) -> io::Result<Child> {
        self.adopt(system::start_aside(command, &self.0.guardian).await?)
    }

    /// Takes over a process that has just started.
    pub(crate) fn adopt(&self, started: Started) -> io::Result<Child> {
        let process = Arc::new(started.process);
        // from here the guard ends the group if the child is dropped
        let guard = Guard(process.clone());
        let pipes = (|| -> io::Result<_> {
            let stdin = started.stdin.map(Stdin::new).transpose()?;
            let stdout = started.stdout.map(system::reader).transpose()?;
            let stderr = match started.stderr {
                Some((name, end)) => Some((name, system::reader(end)?)),
                None => None,
            };
            Ok((stdin, stdout, stderr))
        })();
        let (stdin, stdout, stderr) = match pipes {
            Ok(pipes) => pipes,
            Err(e) => {
                // killed, and waited for as any other child
                drop(guard);
                tokio::spawn(async move { process.ended().await });
                return Err(e);
            }
        };

        let (ended, watched) = watch::channel(None);
        let forward = stderr.map(|(name, pipe)| {
            stderr::forward(pipe, name, process.id(), self.0.log.clone(), self.0.limits)
        });
        tokio::spawn(async move {
            let Some(end) = process.ended().await else {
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

/// The strongest signal that was sent to a child from here. Windows has none: there the first one ends the child, and it
/// counts as `Term`, since a child that can be asked ends on `QUIT` and the end of its stdin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sent {
    #[default]
    Nothing,
    Term,
    Kill,
}

/// What the end of a child means, whatever the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    /// Ended by a signal that stops programs on purpose or because nobody reads them, or on Windows from here.
    Stopped,
    /// By SIGKILL, from here or from outside: likely the OOM killer.
    Killed,
    /// A fault of its own.
    Crashed,
    Unknown,
}

/// How a child ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended {
    /// `None` when it could not be learned: the child survived SIGKILL, or somebody else reaped it.
    pub status: Option<ExitStatus>,
    pub sent: Sent,
}

impl Ended {
    pub fn exit(&self) -> Exit {
        self.status.map_or(Exit::Unknown, system::exit_of)
    }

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

/// Kills the group of a child that is dropped before it ended.
struct Guard(Arc<Process>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.end(Sent::Kill);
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
    pub stdout: Option<ReadPipe>,
    ended: watch::Receiver<Option<Ended>>,
    guard: Guard,
}

impl Child {
    /// The process id, on Unix also the id of its process group.
    pub fn id(&self) -> u32 {
        self.guard.0.id()
    }

    /// Whether it has been reaped, which can be before [`Child::wait`] tells.
    pub(crate) fn has_exited(&self) -> bool {
        self.guard.0.has_ended()
    }

    /// Ends it with all that it started. False when it has ended or may not be signalled.
    pub(crate) fn end(&self, how: Sent) -> bool {
        self.guard.0.end(how)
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
    /// between them; on Windows end of stdin, then the end of its job. Output that is still in `stdout` is read and
    /// discarded, so that a child can finish writing.
    pub async fn stop(mut self, grace: Grace) -> Ended {
        if let Some(stdin) = self.stdin.take() {
            stdin.close().await;
        }
        let stdout = self.stdout.take();
        let mut drain = std::pin::pin!(discard(stdout));
        let steps = [
            (Sent::Nothing, grace.eof),
            (Sent::Term, grace.term),
            (Sent::Kill, grace.term),
        ];
        for (send, wait) in steps {
            if send > Sent::Nothing {
                self.end(send);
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
        tracing::error!("process {} did not end after it was killed", self.id());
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
