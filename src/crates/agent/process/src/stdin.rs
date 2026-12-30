// SPDX-License-Identifier: GPL-3.0-or-later
//! The writing end of the stdin of a child, shared by whoever has something to tell it.

use std::io;
use std::os::fd::OwnedFd;
use std::sync::Arc;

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
        Ok(Self(Arc::new(Inner {
            pipe: Mutex::new(Some(pipe::Sender::from_owned_fd(fd)?)),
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
