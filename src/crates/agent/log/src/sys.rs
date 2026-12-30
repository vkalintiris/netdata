// SPDX-License-Identifier: GPL-3.0-or-later
//! The operating system calls of the logs, and the only `unsafe` of the crate.

use std::io::{self, IoSlice};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd as _, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nix::fcntl::{FcntlArg, SealFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::memfd::{MFdFlags, memfd_create};
use nix::sys::socket::{ControlMessage, MsgFlags, send, sendmsg};

/// Ends the process at once: no exit handlers, which could wait for what a dying process holds.
pub(crate) fn exit_now(code: i32) -> ! {
    // SAFETY: _exit() has no preconditions, it does not return and touches no memory of the process.
    unsafe { libc::_exit(code) }
}

/// Has `handler` called when the process ends by `exit()` or by the return of `main()`. `false` when it will not be.
pub(crate) fn at_exit(handler: extern "C" fn()) -> bool {
    // SAFETY: a function of this program stays valid until the end, and `extern "C"` lets no panic out of it.
    unsafe { libc::atexit(handler) == 0 }
}

pub(crate) fn thread_id() -> u64 {
    nix::unistd::gettid().as_raw().unsigned_abs().into()
}

/// The stderr that the process was given, once a log has taken its place.
enum Given {
    NotYet,
    Kept(Arc<OwnedFd>),
    LetGo,
}

static GIVEN_STDERR: Mutex<Given> = Mutex::new(Given::NotYet);

fn given() -> MutexGuard<'static, Given> {
    GIVEN_STDERR.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn given_stderr() -> Option<Arc<OwnedFd>> {
    match &*given() {
        Given::Kept(fd) => Some(Arc::clone(fd)),
        Given::NotYet | Given::LetGo => None,
    }
}

/// Whoever started the process may wait for the end of its stderr, so a daemon in the background must not hold it.
pub(crate) fn let_go_of_stderr() {
    *given() = Given::LetGo;
}

/// A copy above the numbers that callers and scripts use for files of their own.
fn copy_out_of_the_way(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    let copy = fcntl(fd, FcntlArg::F_DUPFD_CLOEXEC(64))?;
    // SAFETY: fcntl() has just made this descriptor, nothing else owns it
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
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

/// Whether `fd` is the stream that the `JOURNAL_STREAM` variable of systemd names, as `device:inode`.
pub(crate) fn is_stream(fd: BorrowedFd<'_>, journal_stream: &str) -> bool {
    let Some((device, inode)) = journal_stream.split_once(':') else {
        return false;
    };
    let Ok(stat) = nix::sys::stat::fstat(fd) else {
        return false;
    };
    device.parse() == Ok(stat.st_dev) && inode.parse() == Ok(stat.st_ino)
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
    let seals = SealFlag::F_SEAL_SHRINK | SealFlag::F_SEAL_GROW | SealFlag::F_SEAL_WRITE;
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
