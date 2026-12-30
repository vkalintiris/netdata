// SPDX-License-Identifier: GPL-3.0-or-later
//! The outputs. A line has one deadline for all its waiting, and after one stall an output is written without waiting
//! until it takes data again. Only a regular file can take longer: nothing limits the wait for a disk.

use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal as _};
use std::os::fd::{AsFd, AsRawFd as _, BorrowedFd};
use std::os::unix::fs::{FileTypeExt as _, OpenOptionsExt as _};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use nd_files::{Log, Stream};
use nix::fcntl::{FcntlArg, OFlag, fcntl};

use crate::sys;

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
    let open = |path: &str| {
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
            .ok()
    };
    open(&format!("/proc/self/fd/{}", fd.as_raw_fd())).or_else(|| {
        // the daemon may have given up the user that owns the terminal; /dev/tty is open to all, and is this
        // terminal when `tcgetpgrp` answers
        nix::unistd::tcgetpgrp(fd).ok()?;
        open("/dev/tty")
    })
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
pub(crate) fn write_line(
    fd: BorrowedFd<'_>,
    state: &Mutex<StreamState>,
    line: &[u8],
    deadline: Instant,
) -> bool {
    let regular =
        nix::sys::stat::fstat(fd).is_ok_and(|s| s.st_mode & libc::S_IFMT == libc::S_IFREG);
    if regular {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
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
    let terminal;
    let fd = if fd.is_terminal() {
        // without one, writing could hang the daemon: the line is lost instead
        let Some(file) = own_terminal(fd) else {
            return false;
        };
        terminal = file;
        terminal.as_fd()
    } else {
        fd
    };
    let deadline = if state.stalled {
        Instant::now()
    } else {
        deadline
    };
    if state.cut && sys::write_before(fd, b"\n", deadline) == 1 {
        state.cut = false;
    }
    let written = sys::write_before(fd, line, deadline);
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
    let copied = match sys::given_stderr() {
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

    pub(crate) fn stream(&self) -> Option<Stream> {
        self.stream
    }

    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn write(&self, line: &[u8], deadline: Instant) -> bool {
        write_line(self.file.as_fd(), &self.state, line, deadline)
    }
}

/// A datagram socket: the journal or syslog.
pub(crate) struct Datagrams {
    socket: UnixDatagram,
    path: PathBuf,
    stalled: AtomicBool,
}

impl Datagrams {
    pub(crate) fn connect(path: &Path) -> io::Result<Self> {
        let socket = UnixDatagram::unbound()?;
        socket.connect(path)?;
        socket.set_write_timeout(Some(sys::STALL))?;
        Ok(Self {
            socket,
            path: path.to_path_buf(),
            stalled: AtomicBool::new(false),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn try_send(&self, data: &[u8], large_in_memfd: bool) -> io::Result<()> {
        let wait = !self.stalled.load(Ordering::Relaxed);
        match sys::send_datagram(&self.socket, data, wait) {
            Err(e) if large_in_memfd && e.raw_os_error() == Some(libc::EMSGSIZE) => {
                sys::send_memfd(&self.socket, data, wait)
            }
            other => other,
        }
    }

    /// False when the message did not get through.
    pub(crate) fn send(&self, data: &[u8], large_in_memfd: bool) -> bool {
        let mut result = self.try_send(data, large_in_memfd);
        // the receiver was restarted
        if result.as_ref().is_err_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotConnected
            )
        }) && self.socket.connect(&self.path).is_ok()
        {
            result = self.try_send(data, large_in_memfd);
        }
        let stalled = result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock);
        self.stalled.store(stalled, Ordering::Relaxed);
        result.is_ok()
    }
}

/// The journal of the `netdata` namespace wins over the default one, and the host's over the container's.
pub(crate) fn find_journal(host_prefix: &str, wanted: Option<&Path>) -> Option<Datagrams> {
    let is_socket = |p: &Path| p.metadata().is_ok_and(|m| m.file_type().is_socket());
    let mut prefixes = vec![""];
    if !host_prefix.is_empty() {
        prefixes.insert(0, host_prefix);
    }
    let searched = prefixes.iter().flat_map(|prefix| {
        ["journal.netdata", "journal"]
            .map(|dir| PathBuf::from(format!("{prefix}/run/systemd/{dir}/socket")))
    });
    wanted
        .map(Path::to_path_buf)
        .into_iter()
        .chain(searched)
        .filter(|p| is_socket(p))
        .find_map(|p| Datagrams::connect(&p).ok())
}

/// The file, pipe or terminal behind stderr, for messages.
pub(crate) fn name_of_stderr() -> String {
    std::fs::read_link("/proc/self/fd/2")
        .map_or_else(|_| "stderr".to_owned(), |to| to.display().to_string())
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
    match sys::given_stderr() {
        Some(fd) => write_line(fd.as_fd(), state, line, deadline),
        None => write_stderr(state, line, deadline),
    }
}

pub(crate) fn write_stdout(state: &Mutex<StreamState>, line: &[u8], deadline: Instant) -> bool {
    let stdout = io::stdout();
    write_line(stdout.as_fd(), state, line, deadline)
}
