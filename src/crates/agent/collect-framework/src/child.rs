// SPDX-License-Identifier: GPL-3.0-or-later
//! A helper program whose output is read line by line. It never outlives the collector.

use std::{
    io::{self, Read},
    os::{fd::AsFd, unix::process::CommandExt},
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::signal::{Signal, killpg},
    unistd::Pid,
};

use crate::Stop;

/// Longer lines are cut into pieces.
const MAX_LINE: usize = 8192;

#[derive(Debug, PartialEq, Eq)]
pub enum Line<'a> {
    /// Without the end of line.
    Is(&'a str),
    /// The output ended.
    End,
    TimedOut,
    /// The collectors stop.
    Stopped,
}

pub struct Helper<'s> {
    child: Child,
    output: ChildStdout,
    stop: &'s Stop,
    buffer: Vec<u8>,
    /// What was given out by the last call.
    used: usize,
    line: String,
    ended: Option<ExitStatus>,
}

impl<'s> Helper<'s> {
    /// Its errors go where those of this program go.
    pub fn spawn(mut command: Command, stop: &'s Stop) -> io::Result<Self> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // a shell script has children of its own, and all must end
            .process_group(0)
            .spawn()?;
        let output = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        Ok(Self {
            child,
            output,
            stop,
            buffer: Vec::new(),
            used: 0,
            line: String::new(),
            ended: None,
        })
    }

    /// Waits for a line, until `deadline` when there is one.
    pub fn line(&mut self, deadline: Option<Instant>) -> io::Result<Line<'_>> {
        self.buffer.drain(..self.used);
        self.used = 0;
        let mut searched = 0;
        loop {
            let fresh = self.buffer.iter().skip(searched);
            let end = fresh.clone().position(|byte| *byte == b'\n');
            if let Some(end) = end.map(|at| at + searched) {
                return Ok(self.give(end, end + 1));
            }
            searched = self.buffer.len();
            if searched >= MAX_LINE {
                return Ok(self.give(searched, searched));
            }
            if self.stop.is_set() {
                return Ok(Line::Stopped);
            }
            if !self.wait_for_output(deadline)? {
                if self.stop.is_set() {
                    return Ok(Line::Stopped);
                }
                if deadline.is_some_and(|at| Instant::now() >= at) {
                    return Ok(Line::TimedOut);
                }
                continue;
            }
            let mut piece = [0; 4096];
            match self.output.read(&mut piece)? {
                0 if searched == 0 => return Ok(Line::End),
                0 => return Ok(self.give(searched, searched)),
                count => self
                    .buffer
                    .extend_from_slice(piece.get(..count).unwrap_or_default()),
            }
        }
    }

    fn give(&mut self, length: usize, used: usize) -> Line<'_> {
        self.used = used;
        self.line.clear();
        self.line.push_str(&String::from_utf8_lossy(
            self.buffer.get(..length).unwrap_or_default(),
        ));
        Line::Is(&self.line)
    }

    fn wait_for_output(&self, deadline: Option<Instant>) -> io::Result<bool> {
        // without the descriptor of the stop, look at it twice a second
        let longest = Duration::from_millis(if self.stop.fd().is_some() {
            60_000
        } else {
            500
        });
        let left = deadline.map_or(longest, |at| {
            at.saturating_duration_since(Instant::now()).min(longest)
        });
        // rounded up, or the last part of a millisecond would be a busy loop
        let timeout = u16::try_from(left.as_millis() + 1).unwrap_or(u16::MAX);
        let mut fds = vec![PollFd::new(self.output.as_fd(), PollFlags::POLLIN)];
        fds.extend(self.stop.fd().map(|fd| PollFd::new(fd, PollFlags::POLLIN)));
        match poll(&mut fds, PollTimeout::from(timeout)) {
            Ok(_) | Err(Errno::EINTR) => Ok(fds.first().and_then(PollFd::any).unwrap_or_default()),
            Err(error) => Err(error.into()),
        }
    }

    /// Waits for its end, and kills it when that takes longer than `patience` or the collectors stop. None when it was
    /// killed.
    pub fn finish(mut self, patience: Duration) -> io::Result<Option<ExitStatus>> {
        let until = Instant::now() + patience;
        loop {
            self.ended = self.child.try_wait()?;
            if self.ended.is_some() || Instant::now() >= until {
                return Ok(self.ended);
            }
            if !self.stop.sleep(Duration::from_millis(5)) {
                return Ok(None);
            }
        }
    }
}

impl Drop for Helper<'_> {
    fn drop(&mut self) {
        // What it started may outlive it, and is in its group. The number of the group stays taken while it has members or
        // the helper was not waited for; when neither is so, there is nobody to signal.
        if self.ended.is_some() {
            return;
        }
        if let Ok(pid) = i32::try_from(self.child.id()) {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
        // One that became another user cannot be killed, and waiting for it could take for ever. It ends when it writes to
        // the closed pipe.
        if self.child.kill().is_ok() {
            let _ = self.child.wait();
        }
    }
}
