// SPDX-License-Identifier: GPL-3.0-or-later
//! Running a command once and collecting what it prints.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt as _;
use tokio::sync::Semaphore;

use crate::child::{Ended, Sent, Spawner};
use crate::command::{Command, Stdout};

/// How long to collect what a command wrote before it exited, when something else keeps its output open.
const LAST_OUTPUT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// How long the command may run. With [`Command::keep_background`], collecting what it wrote before it exited
    /// may take half a second more.
    pub timeout: Duration,
    /// The output must be shorter than this.
    pub max_output: usize,
}

#[derive(Debug)]
pub struct Output {
    pub stdout: Vec<u8>,
    /// How it ended, which may be unsuccessfully.
    pub ended: Ended,
}

#[derive(Debug)]
pub enum RunError {
    Spawn(io::Error),
    Io(io::Error),
    Deadline,
    TooLong,
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(e) => write!(f, "unable to spawn: {e}"),
            Self::Io(e) => write!(f, "reading the output failed: {e}"),
            Self::Deadline => f.write_str("execution deadline exceeded"),
            Self::TooLong => f.write_str("the output reached its limit"),
        }
    }
}

impl std::error::Error for RunError {}

impl Spawner {
    /// Runs a command to its end; its stdout is always a pipe. On a failure, and when the future is dropped, the
    /// process group is killed.
    pub async fn run(&self, mut command: Command, limits: Limits) -> Result<Output, RunError> {
        command.stdout(Stdout::Pipe);
        let mut child = tokio::time::timeout(limits.timeout, self.start(&command))
            .await
            .map_err(|_| RunError::Deadline)?
            .map_err(RunError::Spawn)?;
        let pipe = child.stdout.take();
        let mut stdout = Vec::new();
        let finished = {
            let mut read = std::pin::pin!(async {
                if let Some(pipe) = pipe {
                    pipe.take(limits.max_output as u64)
                        .read_to_end(&mut stdout)
                        .await
                        .map_err(RunError::Io)?;
                }
                if stdout.len() >= limits.max_output {
                    return Err(RunError::TooLong);
                }
                Ok(())
            });
            let mut read_done = false;
            let within = tokio::time::timeout(limits.timeout, async {
                tokio::select! {
                    result = &mut read => {
                        read_done = true;
                        result?;
                        Ok(child.wait().await)
                    }
                    ended = child.wait() => {
                        if !command.keeps_background {
                            read.as_mut().await?;
                            read_done = true;
                        }
                        Ok(ended)
                    }
                }
            })
            .await;
            let ended = match within {
                Ok(result) => result,
                // it has exited and its end is still on the way, behind the last lines of its stderr
                Err(_) if command.keeps_background && child.has_exited() => Ok(child.wait().await),
                Err(_) => Err(RunError::Deadline),
            };
            match ended {
                // what still runs may hold the pipe open: only what the command itself wrote counts, and the
                // wait for it is not part of the limit
                Ok(ended) if command.keeps_background && !read_done => {
                    match tokio::time::timeout(LAST_OUTPUT, read).await {
                        Ok(Err(e)) => Err(e),
                        _ => Ok(ended),
                    }
                }
                other => other,
            }
        };
        match finished {
            Ok(ended) => Ok(Output { stdout, ended }),
            Err(e) => {
                // nothing is left running or unreaped when this returns
                child.end(Sent::Kill);
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                Err(e)
            }
        }
    }
}

/// Runs commands once, at most so many at a time, as alert notifications need. Clones share the bound.
#[derive(Clone)]
pub struct Pool {
    spawner: Spawner,
    permits: Arc<Semaphore>,
}

impl Pool {
    pub fn new(spawner: Spawner, at_once: usize) -> Self {
        Self {
            spawner,
            permits: Arc::new(Semaphore::new(at_once.max(1))),
        }
    }

    /// Like [`Spawner::run`], after waiting for a free place. The wait is not part of the timeout.
    pub async fn run(&self, command: Command, limits: Limits) -> Result<Output, RunError> {
        // the semaphore is never closed
        let _permit = self.permits.acquire().await;
        self.spawner.run(command, limits).await
    }
}
