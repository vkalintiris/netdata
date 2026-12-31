// SPDX-License-Identifier: GPL-3.0-or-later
//! The two pipes between a supervisor and its caller.

use std::fs;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags};
use nix::sys::stat::{SFlag, fstat};
use nix::unistd::write;

use crate::sys::{inherited_descriptor, status_of_descriptor};

/// Which object a descriptor stands for: device and inode.
type Identity = (libc::dev_t, libc::ino_t);

pub struct ProtocolPipes {
    control: OwnedFd,
    status: OwnedFd,
}

impl ProtocolPipes {
    /// Takes over the two descriptors that the caller passed, if they are what the protocol needs: the reading end of
    /// one pipe and the writing end of another, above stderr, which no other descriptor of this process stands for. A
    /// second one would reach the command, which could then speak for the supervisor or keep a pipe open.
    ///
    /// `private` are other descriptors that must not have a second one either.
    pub fn claim(control: RawFd, status: RawFd, private: &[BorrowedFd<'_>]) -> Option<Self> {
        if control <= libc::STDERR_FILENO || status <= libc::STDERR_FILENO || control == status {
            return None;
        }
        let pipes = Self {
            control: inherited_descriptor(control).ok()?,
            status: inherited_descriptor(status).ok()?,
        };
        let usable = is_pipe_opened_for(&pipes.control, OFlag::O_RDONLY)
            && is_pipe_opened_for(&pipes.status, OFlag::O_WRONLY);

        let mut own = vec![pipes.control.as_fd(), pipes.status.as_fd()];
        own.extend_from_slice(private);
        if !usable || !are_the_only_ones(&own).unwrap_or(false) {
            return None;
        }

        for pipe in [&pipes.control, &pipes.status] {
            fcntl(pipe, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).ok()?;
        }
        // A caller that does not read must not be able to hold up the end of the command.
        fcntl(&pipes.status, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).ok()?;
        Some(pipes)
    }

    pub fn descriptors(&self) -> [BorrowedFd<'_>; 2] {
        [self.control.as_fd(), self.status.as_fd()]
    }

    /// Sends one line of the protocol; `false` when it did not go out as a whole.
    pub fn send(&self, line: &str) -> bool {
        loop {
            match write(&self.status, line.as_bytes()) {
                Err(Errno::EINTR) => {}
                result => return result == Ok(line.len()),
            }
        }
    }

    /// What to watch for the wish of the caller to stop: input or end of the control pipe, a status pipe without reader.
    pub(super) fn poll_for_stop(&self) -> [PollFd<'_>; 2] {
        [
            PollFd::new(self.control.as_fd(), PollFlags::POLLIN),
            PollFd::new(self.status.as_fd(), PollFlags::empty()),
        ]
    }
}

fn is_pipe_opened_for(fd: &OwnedFd, access: OFlag) -> bool {
    let is_pipe = fstat(fd).is_ok_and(|status| {
        SFlag::from_bits_truncate(status.st_mode & SFlag::S_IFMT.bits()) == SFlag::S_IFIFO
    });
    let Ok(flags) = fcntl(fd, FcntlArg::F_GETFL).map(OFlag::from_bits_retain) else {
        return false;
    };
    // A descriptor that only names the pipe says O_RDONLY too, but cannot be read.
    is_pipe && !flags.contains(OFlag::O_PATH) && flags & OFlag::O_ACCMODE == access
}

/// Whether each object in `own` differs from the others and no other descriptor of the process stands for one of them.
fn are_the_only_ones(own: &[BorrowedFd<'_>]) -> std::io::Result<bool> {
    let mut identities: Vec<Identity> = Vec::new();
    for fd in own {
        let identity = identity_of(fd.as_raw_fd())?;
        if identities.contains(&identity) {
            return Ok(false);
        }
        identities.push(identity);
    }
    for entry in fs::read_dir("/proc/self/fd")? {
        let name = entry?.file_name();
        let Some(fd) = name.to_str().and_then(|name| name.parse().ok()) else {
            continue;
        };
        if own.iter().all(|known| known.as_raw_fd() != fd) && identities.contains(&identity_of(fd)?)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn identity_of(fd: RawFd) -> nix::Result<Identity> {
    let status = status_of_descriptor(fd)?;
    Ok((status.st_dev, status.st_ino))
}
