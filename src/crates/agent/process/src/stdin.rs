// SPDX-License-Identifier: GPL-3.0-or-later
//! The writing end of the stdin of a child, shared by whoever has something to tell it.

use std::io;
use std::os::fd::{AsFd as _, OwnedFd};
use std::sync::Arc;

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use tokio::io::AsyncWriteExt as _;
use tokio::net::unix::pipe;
use tokio::sync::{Mutex, watch};

#[derive(Debug)]
struct Inner {
    pipe: Mutex<Option<pipe::Sender>>,
    closed: watch::Sender<bool>,
}

/// Clones share the pipe. One write is never mixed with another.
#[derive(Clone, Debug)]
pub struct Stdin(Arc<Inner>);

impl Stdin {
    pub(crate) fn new(fd: OwnedFd) -> io::Result<Self> {
        let pipe = pipe::Sender::from_owned_fd(fd)?;
        // FreeBSD tells nothing of a pipe whose reader was gone when it was registered: a write would wait for ever
        let is_read = !has_no_reader(&pipe);
        Ok(Self(Arc::new(Inner {
            pipe: Mutex::new(is_read.then_some(pipe)),
            closed: watch::Sender::new(false),
        })))
    }

    /// Writes all of it. Waits for as long as the child does not read, until `Stdin::close`.
    pub async fn write_all(&self, data: &[u8]) -> io::Result<()> {
        let mut closed = self.0.closed.subscribe();
        let write = async {
            match self.0.pipe.lock().await.as_mut() {
                Some(pipe) => pipe.write_all(data).await,
                None => Err(io::ErrorKind::BrokenPipe.into()),
            }
        };
        tokio::select! {
            biased;
            _ = closed.wait_for(|closed| *closed) => Err(io::ErrorKind::BrokenPipe.into()),
            written = write => written,
        }
    }

    /// The child sees the end of its input. Writes in progress fail.
    pub(crate) async fn close(&self) {
        self.0.closed.send_replace(true);
        self.0.pipe.lock().await.take();
    }
}

fn has_no_reader(pipe: &pipe::Sender) -> bool {
    let mut look = [PollFd::new(pipe.as_fd(), PollFlags::POLLOUT)];
    let gone = PollFlags::POLLHUP | PollFlags::POLLERR;
    poll(&mut look, PollTimeout::ZERO).is_ok()
        && look
            .iter()
            .any(|p| p.revents().is_some_and(|e| e.intersects(gone)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn a_child_that_was_gone_at_once_is_not_waited_for() {
        let (read, write) = std::io::pipe().unwrap();
        drop(read);
        let stdin = Stdin::new(write.into()).unwrap();
        let written = tokio::time::timeout(Duration::from_secs(5), stdin.write_all(b"HELLO\n"));
        let error = written.await.unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }
}
