// SPDX-License-Identifier: GPL-3.0-or-later
//! The outputs. None of them lets a log call wait for long: after one stall an output is written without waiting
//! until it takes data again.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{FileTypeExt as _, OpenOptionsExt as _};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use nix::fcntl::{FcntlArg, OFlag, fcntl};

use crate::sys;

#[derive(Default)]
pub(crate) struct StreamState {
    stalled: bool,
    /// The last line was cut, so the next one starts with a newline.
    cut: bool,
}

/// Writes a whole line. A regular file takes it at once; anything else gets a bounded wait.
pub(crate) fn write_line(fd: BorrowedFd<'_>, state: &Mutex<StreamState>, line: &[u8]) {
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let regular =
        nix::sys::stat::fstat(fd).is_ok_and(|s| s.st_mode & libc::S_IFMT == libc::S_IFREG);
    if regular {
        let mut rest = line;
        while !rest.is_empty() {
            match nix::unistd::write(fd, rest) {
                Ok(n) if n > 0 => rest = rest.get(n..).unwrap_or_default(),
                Err(nix::errno::Errno::EINTR) => {}
                // there is nowhere to report that the log cannot be written
                _ => break,
            }
        }
        return;
    }
    let wait = if state.stalled {
        Default::default()
    } else {
        sys::STALL
    };
    let deadline = Instant::now() + wait;
    if state.cut && sys::write_before(fd, b"\n", deadline) == 1 {
        state.cut = false;
    }
    let written = sys::write_before(fd, line, deadline);
    state.stalled = written < line.len();
    if written > 0 {
        state.cut = state.stalled;
    }
}

pub(crate) struct LogFile {
    file: File,
    state: Mutex<StreamState>,
}

impl LogFile {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        // a FIFO without a reader must not block the daemon
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o664)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)?;
        // only the open must not block: children inherit this file, and expect it to
        fcntl(&file, FcntlArg::F_SETFL(OFlag::O_APPEND))?;
        Ok(Self {
            file,
            state: Mutex::default(),
        })
    }

    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn write(&self, line: &[u8]) {
        write_line(self.file.as_fd(), &self.state, line);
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

pub(crate) fn write_stderr(state: &Mutex<StreamState>, line: &[u8]) {
    let stderr = io::stderr();
    write_line(stderr.as_fd(), state, line);
}

pub(crate) fn write_stdout(state: &Mutex<StreamState>, line: &[u8]) {
    let stdout = io::stdout();
    write_line(stdout.as_fd(), state, line);
}
