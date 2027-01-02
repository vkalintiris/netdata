// SPDX-License-Identifier: GPL-3.0-or-later
//! The socket on which the commands of `netdatacli` arrive. A command ends where the client closes its side.

use std::io;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use crate::directories::remove;
use crate::protocol::{Answer, MAX_COMMAND};

/// The open socket. Its file is removed when this is dropped.
pub struct Channel {
    listener: UnixListener,
    path: PathBuf,
}

impl Channel {
    /// The umask gives it to the user and the group of the daemon.
    pub fn open(path: &Path) -> io::Result<Self> {
        remove(path);
        Ok(Self {
            listener: UnixListener::bind(path)?,
            path: path.to_path_buf(),
        })
    }

    /// What a daemon that cannot stop in order has to remove.
    pub fn file(&self) -> Option<&Path> {
        Some(&self.path)
    }

    pub async fn accept(&mut self) -> io::Result<Client> {
        let (client, _) = self.listener.accept().await?;
        Ok(Client(client))
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        remove(&self.path);
    }
}

pub struct Client(UnixStream);

impl Client {
    /// Its command, cut at the longest that is allowed.
    pub async fn command(&mut self) -> io::Result<Vec<u8>> {
        let mut line = Vec::new();
        (&mut self.0)
            .take(MAX_COMMAND as u64)
            .read_to_end(&mut line)
            .await?;
        // what is too long is read and forgotten, so that the client can finish
        tokio::io::copy(&mut self.0, &mut tokio::io::sink()).await?;
        Ok(line)
    }

    /// A client that went away needs no answer.
    pub async fn answer(mut self, answer: &Answer) {
        let _ = self.0.write_all(&answer.encode()).await;
        let _ = self.0.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::commands::{Command, Commands, serve};

    #[tokio::test]
    async fn a_command_that_is_too_long_is_cut_and_a_silent_client_does_not_hold_up_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("socket");
        // left by a run that crashed
        std::fs::write(&path, "").unwrap();
        let commands = Arc::new(Commands::default());
        commands.set_ready();
        commands.on(Command::AclkState, |arguments| Answer::ok(arguments));
        let stopping = CancellationToken::new();
        let channel = Channel::open(&path).unwrap();
        let serving = tokio::spawn(serve(channel, commands, stopping.clone()));

        let mut client = UnixStream::connect(&path).await.unwrap();
        let sent = format!("aclk-state {}", "x".repeat(20_000));
        client.write_all(sent.as_bytes()).await.unwrap();
        client.shutdown().await.unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).await.unwrap();
        let kept = "x".repeat(MAX_COMMAND - "aclk-state ".len());
        assert_eq!(answer, format!("X0\0O{kept}"));

        let _silent = UnixStream::connect(&path).await.unwrap();
        stopping.cancel();
        nd_test::in_time_async("the end", serving).await.unwrap();
        assert!(!path.exists());
    }
}
