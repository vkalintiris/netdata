// SPDX-License-Identifier: GPL-3.0-or-later
//! The named pipe on which the commands of `netdatacli` arrive. Commands and answers end with [`END`], see [`nd_cli`].

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nd_sys::windows::with_private_access;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::time::timeout;

use crate::protocol::{Answer, END, MAX_COMMAND};

/// How long a client may take to read its answer and go away.
const GOODBYE: Duration = Duration::from_secs(2);

/// One more end of the pipe, for a client of this machine that is an administrator or SYSTEM. With `first` it fails if
/// there is a pipe of this name already, which could be anybody's.
fn instance(name: &Path, first: bool) -> io::Result<NamedPipeServer> {
    with_private_access(|attributes| {
        let mut options = ServerOptions::new();
        options
            .first_pipe_instance(first)
            .reject_remote_clients(true);
        // SAFETY: these are attributes of security, which live until the call is over
        unsafe { options.create_with_security_attributes_raw(name, attributes) }
    })
}

pub struct Channel {
    name: PathBuf,
    /// The end that the next client gets.
    waiting: Option<NamedPipeServer>,
}

impl Channel {
    pub fn open(name: &Path) -> io::Result<Self> {
        Ok(Self {
            waiting: Some(instance(name, true)?),
            name: name.to_path_buf(),
        })
    }

    /// A pipe is gone with its process.
    pub fn file(&self) -> Option<&Path> {
        None
    }

    /// Can be cancelled: no client gets lost.
    pub async fn accept(&mut self) -> io::Result<Client> {
        let waiting = match &mut self.waiting {
            Some(waiting) => waiting,
            none => none.insert(instance(&self.name, false)?),
        };
        let connected = waiting.connect().await;
        // made before the other one can close: while there is one, nobody else can make a pipe of this name
        let next = instance(&self.name, false)
            .inspect_err(|e| tracing::error!("Cannot wait for another client of netdatacli: {e}"));
        let client = std::mem::replace(&mut self.waiting, next.ok());
        connected?;
        client.map(Client).ok_or(io::ErrorKind::NotConnected.into())
    }
}

pub struct Client(NamedPipeServer);

impl Client {
    /// Its command, cut at the longest that is allowed.
    pub async fn command(&mut self) -> io::Result<Vec<u8>> {
        let mut line = Vec::new();
        let mut buffer = vec![0; 4096];
        loop {
            let size = self.0.read(&mut buffer).await?;
            let read = buffer.get(..size).unwrap_or_default();
            let end = read.iter().position(|byte| *byte == END);
            line.extend_from_slice(read.get(..end.unwrap_or(size)).unwrap_or_default());
            // what is too long is read and forgotten, so that the client can finish
            line.truncate(MAX_COMMAND);
            if end.is_some() {
                return Ok(line);
            }
            if size == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }

    /// A client that went away needs no answer.
    pub async fn answer(mut self, answer: &Answer) {
        let mut bytes = answer.encode();
        bytes.push(END);
        let all = async {
            self.0.write_all(&bytes).await?;
            // what the client has not read yet would be lost with this end: it closes first
            self.0.read(&mut [0; 1]).await
        };
        let _ = timeout(GOODBYE, all).await;
    }
}
