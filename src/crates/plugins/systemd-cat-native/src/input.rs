// SPDX-License-Identifier: GPL-3.0-or-later
//! The lines of the input, with the chance to do something else while none arrives.

use std::io;
use std::os::fd::{AsFd as _, BorrowedFd};
use std::time::Duration;

use memchr::memchr;
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

pub(crate) enum Next<'a> {
    /// A line without its newline. The last one of the input may not have had one.
    Line(&'a [u8]),
    /// Nothing arrived in the time given.
    Idle,
    End,
}

/// Lines of a file, pipe, socket or terminal.
pub(crate) struct Lines {
    fd: io::Stdin,
    /// Its first `filled` bytes are input; the rest is room for more.
    buffer: Vec<u8>,
    filled: usize,
    /// Where the next line starts in `buffer`.
    start: usize,
    /// Up to where `buffer` is known to have no newline.
    searched: usize,
    ended: bool,
}

/// How much one read may take.
const CHUNK: usize = 64 * 1024;

impl Lines {
    pub(crate) fn stdin() -> Self {
        Self {
            fd: io::stdin(),
            buffer: Vec::new(),
            filled: 0,
            start: 0,
            searched: 0,
            ended: false,
        }
    }

    /// The next line, waiting for it at most `idle`, or for as long as it takes.
    pub(crate) fn next(&mut self, idle: Option<Duration>) -> io::Result<Next<'_>> {
        loop {
            let unsearched = self
                .buffer
                .get(self.searched..self.filled)
                .unwrap_or_default();
            if let Some(at) = memchr(b'\n', unsearched) {
                let (start, end) = (self.start, self.searched + at);
                self.start = end + 1;
                self.searched = self.start;
                return Ok(Next::Line(self.buffer.get(start..end).unwrap_or_default()));
            }
            self.searched = self.filled;
            if self.ended {
                let start = std::mem::replace(&mut self.start, self.filled);
                return Ok(match self.buffer.get(start..self.filled) {
                    Some(rest) if !rest.is_empty() => Next::Line(rest),
                    _ => Next::End,
                });
            }
            if !wait(self.fd.as_fd(), idle)? {
                return Ok(Next::Idle);
            }
            self.fill()?;
        }
    }

    fn fill(&mut self) -> io::Result<()> {
        // what has been taken makes room; not when nothing was, or a long line would be copied at every read
        if self.start > 0 {
            self.buffer.copy_within(self.start..self.filled, 0);
            self.filled -= self.start;
            self.searched -= self.start;
            self.start = 0;
        }
        if self.buffer.len() < self.filled + CHUNK {
            self.buffer.resize(self.filled + CHUNK, 0);
        }
        let room = self.buffer.get_mut(self.filled..).unwrap_or_default();
        // past the buffer of `Stdin`, which `poll` cannot see into
        match nix::unistd::read(self.fd.as_fd(), room) {
            Ok(0) => self.ended = true,
            Ok(n) => self.filled += n,
            Err(Errno::EINTR | Errno::EAGAIN) => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}

/// True when a read of `fd` will not block: there is data, or an end or error to learn of.
fn wait(fd: BorrowedFd<'_>, idle: Option<Duration>) -> io::Result<bool> {
    let timeout = idle.map_or(PollTimeout::NONE, |d| {
        PollTimeout::try_from(d).unwrap_or(PollTimeout::MAX)
    });
    let mut fds = [PollFd::new(fd, PollFlags::POLLIN)];
    loop {
        match poll(&mut fds, timeout) {
            Ok(n) => return Ok(n > 0),
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}
