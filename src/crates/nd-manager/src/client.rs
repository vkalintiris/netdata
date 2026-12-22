// SPDX-License-Identifier: GPL-3.0-or-later

//! The caller's side of a channel, for programs the manager started.

use crate::proto::{CHANNEL_ENV, MAX_REQUEST, Request, Status};
use crate::sys::{check, send_packet, socketpair};
use std::io::{self, BufRead, BufReader};
use std::net::Shutdown;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

pub struct Channel(OwnedFd);

/// A requested program. Dropping it asks the manager to stop the program.
pub struct Process(BufReader<UnixStream>);

impl Channel {
    /// Takes the channel this process inherited, or `None` when it was not started by the manager.
    ///
    /// # Safety
    /// Call it once, before anything else in the process can use the descriptor.
    pub unsafe fn from_env() -> io::Result<Option<Self>> {
        let Some(value) = std::env::var_os(CHANNEL_ENV) else {
            return Ok(None);
        };
        let fd = value
            .to_str()
            .and_then(|v| v.parse().ok())
            .ok_or(io::ErrorKind::InvalidInput)?;
        unsafe {
            check(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
            Ok(Some(Self(OwnedFd::from_raw_fd(fd))))
        }
    }

    pub fn start(&self, request: &Request, stdio: [BorrowedFd; 3]) -> io::Result<Process> {
        let data = serde_json::to_vec(request)?;
        if data.len() > MAX_REQUEST {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.send_raw(&data, stdio)
    }

    #[doc(hidden)]
    pub fn send_raw(&self, data: &[u8], stdio: [BorrowedFd; 3]) -> io::Result<Process> {
        let (ours, theirs) = socketpair(libc::SOCK_STREAM)?;
        send_packet(
            self.0.as_fd(),
            data,
            &[stdio[0], stdio[1], stdio[2], theirs.as_fd()],
        )?;
        Ok(Process(BufReader::new(ours.into())))
    }

    #[doc(hidden)]
    pub fn send_with_fds(&self, data: &[u8], fds: &[BorrowedFd]) -> io::Result<()> {
        send_packet(self.0.as_fd(), data, fds)
    }
}

impl Process {
    /// The next status, or `None` once the manager will send no more.
    pub fn next_status(&mut self) -> io::Result<Option<Status>> {
        let mut line = String::new();
        match self.0.read_line(&mut line)? {
            0 => Ok(None),
            _ => Ok(Some(serde_json::from_str(&line)?)),
        }
    }

    /// Asks the manager to stop the program. Its exit is still reported.
    pub fn stop(&self) -> io::Result<()> {
        self.0.get_ref().shutdown(Shutdown::Write)
    }
}
