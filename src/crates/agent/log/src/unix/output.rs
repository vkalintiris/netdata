// SPDX-License-Identifier: GPL-3.0-or-later
//! Files, terminals and pipes as outputs, and the stderr of the process. A line has one deadline for all its waiting, and
//! after one stall an output is written without waiting until it takes data again. Only a regular file can take longer:
//! nothing limits the wait for a disk.

use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal as _};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use nd_files::{Log, Stream};
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::stat::{FileStat, fstat};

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

fn given_stderr() -> Option<Arc<OwnedFd>> {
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

/// Lets the stderr of the process lead to a log.
pub(crate) fn redirect_stderr(to: &LogFile) -> io::Result<()> {
    let mut given = given();
    if matches!(*given, Given::NotYet) {
        // without a copy the redirection still counts for more
        if let Ok(copy) = copy_out_of_the_way(io::stderr().as_fd()) {
            *given = Given::Kept(Arc::new(copy));
        }
    }
    drop(given);
    nix::unistd::dup2_stderr(&to.file).map_err(io::Error::from)
}

/// Writes to a pipe, socket or terminal, waiting for room at most until `deadline`. Returns the bytes written.
///
/// A pipe or socket that reports room takes `PIPE_BUF` bytes without blocking. A terminal does not promise that,
/// so its `fd` must be non-blocking.
fn write_before(fd: BorrowedFd<'_>, buf: &[u8], deadline: Instant) -> usize {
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

#[derive(Default)]
pub(crate) struct StreamState {
    stalled: bool,
    /// The last line was cut, so the next one starts with a newline.
    cut: bool,
}

/// The lock of a stream, unless it is not free by `deadline`.
fn lock_before<T>(mutex: &Mutex<T>, deadline: Instant) -> Option<MutexGuard<'_, T>> {
    let mut pause = Duration::from_micros(10);
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        std::thread::sleep(pause.min(left));
        pause = (pause * 2).min(Duration::from_millis(1));
    }
}

/// A non-blocking open file of our own for the terminal `fd`: a blocking write to a terminal can wait for its
/// reader whatever `poll` said, and `O_NONBLOCK` on `fd` itself would reach every process that shares it.
fn own_terminal(fd: BorrowedFd<'_>) -> Option<File> {
    nd_sys::unix::reopen_terminal(fd).ok().or_else(|| {
        // the daemon may have given up the user that owns the terminal; /dev/tty is open to all, and is this
        // terminal when `tcgetpgrp` answers
        nix::unistd::tcgetpgrp(fd).ok()?;
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open("/dev/tty")
            .ok()
    })
}

/// The same for a pipe with a name, of which `poll` of macOS reports room that it does not have. `None` for one without a
/// name, where the report is true.
fn own_fifo(fd: BorrowedFd<'_>) -> Option<File> {
    let is_fifo = |s: &FileStat| s.st_mode & libc::S_IFMT == libc::S_IFIFO;
    let given = fstat(fd).ok().filter(is_fifo)?;
    let own = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
        .open(nd_sys::unix::path_of(fd)?)
        .ok()?;
    // the name may belong to another one by now
    let found = fstat(&own).ok()?;
    ((found.st_dev, found.st_ino) == (given.st_dev, given.st_ino)).then_some(own)
}

/// Returns the bytes written: fewer than given when the disk is full or fails.
fn write_regular(fd: BorrowedFd<'_>, data: &[u8]) -> usize {
    let mut written = 0;
    while let Some(rest) = data.get(written..).filter(|r| !r.is_empty()) {
        match nix::unistd::write(fd, rest) {
            Ok(n) if n > 0 => written += n,
            Err(nix::errno::Errno::EINTR) => {}
            _ => break,
        }
    }
    written
}

/// Writes a whole line. A regular file takes it at once; anything else is waited for until `deadline` at most,
/// and loses the line, or the end of it, after that: then the answer is `false`.
fn write_line(
    fd: BorrowedFd<'_>,
    state: &Mutex<StreamState>,
    line: &[u8],
    deadline: Instant,
) -> bool {
    let regular = fstat(fd).is_ok_and(|s| s.st_mode & libc::S_IFMT == libc::S_IFREG);
    if regular {
        let mut state = nd_base::lock(state);
        if state.cut && write_regular(fd, b"\n") == 1 {
            state.cut = false;
        }
        let written = write_regular(fd, line);
        if written > 0 {
            state.cut = written < line.len();
        }
        return written == line.len();
    }
    let Some(mut state) = lock_before(state, deadline) else {
        return false;
    };
    let own = if fd.is_terminal() {
        let terminal = own_terminal(fd);
        // without one, writing could hang the daemon: the line is lost instead
        if terminal.is_none() {
            return false;
        }
        terminal
    } else if cfg!(target_os = "macos") {
        own_fifo(fd)
    } else {
        None
    };
    let fd = own.as_ref().map_or(fd, |own| own.as_fd());
    let deadline = if state.stalled {
        Instant::now()
    } else {
        deadline
    };
    if state.cut && write_before(fd, b"\n", deadline) == 1 {
        state.cut = false;
    }
    let written = write_before(fd, line, deadline);
    state.stalled = written < line.len();
    if written > 0 {
        state.cut = state.stalled;
    }
    !state.stalled
}

/// A copy of an output that the process was started with. Its user may not be allowed to open it again, and stderr goes to
/// the collector log later. `before` is a log that had this stderr: a daemon in the background keeps no other copy.
fn copy(stream: Stream, before: Option<&LogFile>) -> io::Result<File> {
    if stream == Stream::Output {
        return Ok(io::stdout().as_fd().try_clone_to_owned()?.into());
    }
    if let Some(before) = before {
        return before.file.try_clone();
    }
    let copied = match given_stderr() {
        Some(given) => given.try_clone()?,
        None => io::stderr().as_fd().try_clone_to_owned()?,
    };
    Ok(copied.into())
}

pub(crate) struct LogFile {
    file: File,
    /// It is an output of the process, not a file of the daemon.
    stream: Option<Stream>,
    state: Mutex<StreamState>,
}

impl LogFile {
    /// `user` is who the daemon will run as. It matters as long as this process is root.
    pub(crate) fn open(path: &Path, user: Option<u32>, before: Option<&Self>) -> io::Result<Self> {
        let (file, stream) = match nd_files::open_log(path, user)? {
            Log::Stream(stream) => (copy(stream, before)?, Some(stream)),
            Log::File(file) => {
                // only the open must not block: children inherit this file, and expect it to
                fcntl(&file, FcntlArg::F_SETFL(OFlag::O_APPEND))?;
                (file, None)
            }
        };
        Ok(Self {
            file,
            stream,
            state: Mutex::default(),
        })
    }

    /// It is the stderr that the process was started with.
    pub(crate) fn is_given_stderr(&self) -> bool {
        self.stream == Some(Stream::Error)
    }

    pub(crate) fn is_output_of_process(&self) -> bool {
        self.stream.is_some()
    }

    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn write(&self, line: &[u8], deadline: Instant) -> bool {
        write_line(self.file.as_fd(), &self.state, line, deadline)
    }
}

/// For a child process.
pub(crate) fn copy_of_stderr() -> io::Result<File> {
    Ok(io::stderr().as_fd().try_clone_to_owned()?.into())
}

/// The file, pipe or terminal behind stderr, for messages.
pub(crate) fn name_of_stderr() -> String {
    nd_sys::unix::path_of(io::stderr())
        .map_or_else(|| "stderr".to_owned(), |to| to.display().to_string())
}

pub(crate) fn write_stderr(state: &Mutex<StreamState>, line: &[u8], deadline: Instant) -> bool {
    let stderr = io::stderr();
    write_line(stderr.as_fd(), state, line, deadline)
}

/// For what no log takes: the stderr that the process was given.
pub(crate) fn write_given_stderr(
    state: &Mutex<StreamState>,
    line: &[u8],
    deadline: Instant,
) -> bool {
    match given_stderr() {
        Some(fd) => write_line(fd.as_fd(), state, line, deadline),
        None => write_stderr(state, line, deadline),
    }
}

pub(crate) fn write_stdout(state: &Mutex<StreamState>, line: &[u8], deadline: Instant) -> bool {
    let stdout = io::stdout();
    write_line(stdout.as_fd(), state, line, deadline)
}
