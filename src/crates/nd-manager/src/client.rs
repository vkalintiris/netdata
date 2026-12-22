// SPDX-License-Identifier: GPL-3.0-or-later

//! The caller's side of a channel, for programs the manager started.

use crate::caps::has_ambient_set;
use crate::proto::{CHANNEL_ENV, MAX_REQUEST, PROGRAMS_ENV, Request, Status};
use crate::sys::{check, prctl, send_packet, socketpair};
use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader};
use std::net::Shutdown;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

pub struct Channel {
    socket: OwnedFd,
    programs: BTreeSet<String>,
}

/// A requested program. Dropping it asks the manager to stop the program.
pub struct Process(BufReader<UnixStream>);

impl Channel {
    /// Takes the channel this process inherited, or `None` when it was not started by the manager. Removes its
    /// variables, which would mislead the processes this one starts.
    ///
    /// # Safety
    /// Call it once, before anything else in the process can use the descriptor or the environment.
    pub unsafe fn from_env() -> io::Result<Option<Self>> {
        let Some(value) = std::env::var_os(CHANNEL_ENV) else {
            return Ok(None);
        };
        let fd = value
            .to_str()
            .and_then(|v| v.parse().ok())
            .ok_or(io::ErrorKind::InvalidInput)?;
        unsafe {
            let programs = std::env::var(PROGRAMS_ENV).unwrap_or_default();
            std::env::remove_var(CHANNEL_ENV);
            std::env::remove_var(PROGRAMS_ENV);
            check(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
            Ok(Some(Self {
                socket: OwnedFd::from_raw_fd(fd),
                programs: programs.split_whitespace().map(String::from).collect(),
            }))
        }
    }

    /// The programs the manager starts for this process.
    pub fn programs(&self) -> &BTreeSet<String> {
        &self.programs
    }

    /// The program gets `extra` as fd 3 and upwards, if the policy allows it that many.
    pub fn start(
        &self,
        request: &Request,
        stdio: [BorrowedFd; 3],
        extra: &[BorrowedFd],
    ) -> io::Result<Process> {
        let data = serde_json::to_vec(request)?;
        if data.len() > MAX_REQUEST {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.send_raw(&data, stdio, extra)
    }

    #[doc(hidden)]
    pub fn send_raw(
        &self,
        data: &[u8],
        stdio: [BorrowedFd; 3],
        extra: &[BorrowedFd],
    ) -> io::Result<Process> {
        let (ours, theirs) = socketpair(libc::SOCK_STREAM)?;
        let mut fds = stdio.to_vec();
        fds.push(theirs.as_fd());
        fds.extend(extra);
        send_packet(self.socket.as_fd(), data, &fds)?;
        Ok(Process(BufReader::new(ours.into())))
    }

    #[doc(hidden)]
    pub fn send_with_fds(&self, data: &[u8], fds: &[BorrowedFd]) -> io::Result<()> {
        send_packet(self.socket.as_fd(), data, fds)
    }
}

/// For waiting with a time limit: readable when next_status() has something.
impl AsFd for Process {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.get_ref().as_fd()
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

/// Keeps the capabilities of this process from the programs it executes. The manager can only grant ambient
/// capabilities, which are inherited, unlike those of a file; and it cannot prevent that, because the kernel would then
/// not give them to the first program either. Call it before creating threads: it changes only the calling one.
pub fn keep_capabilities_private() -> io::Result<()> {
    if !has_ambient_set() {
        return Ok(());
    }
    let clear = libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong;
    check(prctl(libc::PR_CAP_AMBIENT, clear, 0)).map(|_| ())
}
