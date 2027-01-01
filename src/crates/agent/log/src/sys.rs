// SPDX-License-Identifier: GPL-3.0-or-later
//! The operating system calls of the logs.

use std::io::{self, IoSlice};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub(crate) use nd_sys::{at_exit, exit_now, thread_id};
use nix::fcntl::{FcntlArg, SealFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::memfd::{MFdFlags, memfd_create};
use nix::sys::socket::{ControlMessage, MsgFlags, send, sendmsg};

/// The stderr that the process was given, once a log has taken its place.
enum Given {
    NotYet,
    Kept(Arc<OwnedFd>),
    LetGo,
}

static GIVEN_STDERR: Mutex<Given> = Mutex::new(Given::NotYet);

fn given() -> MutexGuard<'static, Given> {
    nd_base::lock(&GIVEN_STDERR)
}

pub(crate) fn given_stderr() -> Option<Arc<OwnedFd>> {
    match &*given() {
        Given::Kept(fd) => Some(Arc::clone(fd)),
        Given::NotYet | Given::LetGo => None,
    }
}

/// Whoever started the process may wait for the end of its output, so a daemon in the background must not hold it.
pub(crate) fn let_go_of_output() {
    *given() = Given::LetGo;
    if let Err(e) = nix::unistd::dup2_stdout(io::stderr()) {
        tracing::error!("Cannot let go of the standard output: {e}");
    }
}

/// A copy above the numbers that callers and scripts use for files of their own.
fn copy_out_of_the_way(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    nd_sys::unix::duplicate_above(fd, 64)
}

pub(crate) fn redirect_stderr(to: BorrowedFd<'_>) -> io::Result<()> {
    let mut given = given();
    if matches!(*given, Given::NotYet) {
        // without a copy the redirection still counts for more
        if let Ok(copy) = copy_out_of_the_way(io::stderr().as_fd()) {
            *given = Given::Kept(Arc::new(copy));
        }
    }
    drop(given);
    nix::unistd::dup2_stderr(to).map_err(io::Error::from)
}

/// Writes to a pipe, socket or terminal, waiting for room at most until `deadline`. Returns the bytes written.
///
/// A pipe or socket that reports room takes `PIPE_BUF` bytes without blocking. A terminal does not promise that,
/// so its `fd` must be non-blocking.
pub(crate) fn write_before(fd: BorrowedFd<'_>, buf: &[u8], deadline: Instant) -> usize {
    let mut written = 0;
    while let Some(rest) = buf.get(written..).filter(|r| !r.is_empty()) {
        let wait = deadline.saturating_duration_since(Instant::now());
        let timeout = PollTimeout::try_from(wait).unwrap_or(PollTimeout::MAX);
        let mut fds = [PollFd::new(fd, PollFlags::POLLOUT)];
        match poll(&mut fds, timeout) {
            Ok(0) => break,
            Ok(_) => {}
            Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => break,
        }
        let chunk = rest.get(..libc::PIPE_BUF).unwrap_or(rest);
        match nix::unistd::write(fd, chunk) {
            Ok(0) => break,
            Ok(n) => {
                written += n;
                // past the deadline, only what goes in at once: a reader that trickles must not extend the call
                if wait.is_zero() && n < chunk.len() {
                    break;
                }
            }
            Err(nix::errno::Errno::EINTR) if !wait.is_zero() => {}
            // a terminal can report room and have none, or another writer of the same pipe took it
            Err(nix::errno::Errno::EAGAIN) if !wait.is_zero() => {
                std::thread::sleep(wait.min(Duration::from_millis(10)));
            }
            Err(_) => break,
        }
    }
    written
}

/// Sends one datagram. With `wait` false, a full socket fails at once.
pub(crate) fn send_datagram(socket: &UnixDatagram, data: &[u8], wait: bool) -> io::Result<()> {
    let mut flags = MsgFlags::MSG_NOSIGNAL;
    if !wait {
        flags |= MsgFlags::MSG_DONTWAIT;
    }
    send(socket.as_raw_fd(), data, flags)?;
    Ok(())
}

/// A memory file with `data`, that nothing can change any more and that children do not inherit.
fn sealed_memfd(data: &[u8]) -> io::Result<OwnedFd> {
    let flags = MFdFlags::MFD_ALLOW_SEALING | MFdFlags::MFD_CLOEXEC;
    let memfd = memfd_create(c"journald", flags)?;
    let mut rest = data;
    while !rest.is_empty() {
        let n = nix::unistd::write(memfd.as_fd(), rest)?;
        rest = rest.get(n..).unwrap_or_default();
    }
    // journald before version 255 takes no file that could still be sealed further
    let seals = SealFlag::F_SEAL_SEAL
        | SealFlag::F_SEAL_SHRINK
        | SealFlag::F_SEAL_GROW
        | SealFlag::F_SEAL_WRITE;
    fcntl(memfd.as_fd(), FcntlArg::F_ADD_SEALS(seals))?;
    Ok(memfd)
}

/// Passes `data` to the journal in a sealed memory file, for what does not fit in a datagram.
pub(crate) fn send_memfd(socket: &UnixDatagram, data: &[u8], wait: bool) -> io::Result<()> {
    let memfd = sealed_memfd(data)?;

    let fds = [memfd.as_raw_fd()];
    let mut flags = MsgFlags::MSG_NOSIGNAL;
    if !wait {
        flags |= MsgFlags::MSG_DONTWAIT;
    }
    let empty: [IoSlice<'_>; 0] = [];
    sendmsg::<()>(
        socket.as_raw_fd(),
        &empty,
        &[ControlMessage::ScmRights(&fds)],
        flags,
        None,
    )?;
    Ok(())
}

/// How long one line may wait for an output that does not take data.
pub(crate) const STALL: Duration = Duration::from_secs(1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_file_is_not_inherited() {
        let memfd = sealed_memfd(b"MESSAGE=x\n").unwrap();
        let flags = fcntl(memfd.as_fd(), FcntlArg::F_GETFD).unwrap();
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
    }
}
