// SPDX-License-Identifier: GPL-3.0-or-later
//! The stdout of a plugin as lines.

use std::time::Duration;

use nd_plugin_proto::LineBuffer;
use tokio::io::AsyncReadExt as _;
use tokio::net::unix::pipe;
use tokio::sync::watch;
use tokio::time::Instant;

/// Why there are no more lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinesEnd {
    /// The plugin closed its stdout or exited.
    Eof,
    /// Nothing came for too long.
    Timeout,
    /// A line passed [`nd_plugin_proto::DEFERRED_MAX`].
    TooLong,
    /// The daemon is stopping.
    Shutdown,
}

/// C: `pluginsd_read_timeout_ms()`. A plugin may be silent for a whole collection interval.
pub(super) fn read_timeout(update_every: u32) -> Duration {
    Duration::from_secs((u64::from(update_every) * 2).max(120))
}

pub struct Lines {
    pipe: pipe::Receiver,
    shutdown: watch::Receiver<bool>,
    buffer: Box<[u8]>,
    start: usize,
    filled: usize,
    partial: LineBuffer,
    timeout: Duration,
    deadline: Instant,
    end: Option<LinesEnd>,
}

impl Lines {
    pub(super) fn new(
        pipe: pipe::Receiver,
        timeout: Duration,
        shutdown: watch::Receiver<bool>,
    ) -> Self {
        Self {
            pipe,
            shutdown,
            buffer: vec![0; nd_plugin_proto::LINE_MAX].into_boxed_slice(),
            start: 0,
            filled: 0,
            partial: LineBuffer::new(),
            timeout,
            deadline: Instant::now() + timeout,
            end: None,
        }
    }

    /// Why [`Lines::next`] returned `None`.
    pub fn end(&self) -> Option<LinesEnd> {
        self.end
    }

    pub(super) fn into_pipe(self) -> pipe::Receiver {
        self.pipe
    }

    /// The next line with its newline; `None` when no more will come. Cancel safe.
    pub async fn next(&mut self) -> Option<&[u8]> {
        loop {
            if self.end.is_some() {
                return None;
            }
            let ready = self.buffer.get(self.start..self.filled).unwrap_or_default();
            if ready.contains(&b'\n') {
                break;
            }
            if !ready.is_empty() {
                // the start of a line: kept until the rest arrives
                let mut input = ready;
                if self.partial.next_line(&mut input).is_err() {
                    self.end = Some(LinesEnd::TooLong);
                }
                self.start = self.filled;
                continue;
            }
            self.fill().await;
        }
        let mut input = self.buffer.get(self.start..self.filled)?;
        let line = self.partial.next_line(&mut input);
        self.start = self.filled - input.len();
        match line {
            Ok(line) => line,
            Err(_) => {
                self.end = Some(LinesEnd::TooLong);
                None
            }
        }
    }

    async fn fill(&mut self) {
        let read = tokio::select! {
            biased;
            _ = self.shutdown.wait_for(|stop| *stop) => {
                self.end = Some(LinesEnd::Shutdown);
                return;
            }
            read = self.pipe.read(&mut self.buffer) => read,
            () = tokio::time::sleep_until(self.deadline) => {
                self.end = Some(LinesEnd::Timeout);
                return;
            }
        };
        match read {
            Ok(length @ 1..) => {
                self.start = 0;
                self.filled = length;
                self.deadline = Instant::now() + self.timeout;
            }
            // a line without its newline is not a command
            _ => self.end = Some(LinesEnd::Eof),
        }
    }
}
