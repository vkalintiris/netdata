// SPDX-License-Identifier: GPL-3.0-or-later
//! The way to the daemon on Windows: a named pipe that only SYSTEM and the administrators may open.
//!
//! No side of such a pipe can be closed alone, so a command and an answer end with [`END`](crate::END). The C agent for
//! Windows has a socket of MSYS in its run directory instead, which no native program can use: each `netdatacli` works with
//! the daemon that came with it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nd_sys::windows::install_root;
use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

use crate::{END, is_whole_answer, pipe_name};

/// How long all pipes of the daemon may be taken by other clients. It opens a new one for each.
const BUSY: Duration = Duration::from_secs(10);

/// The pipe: that of `NETDATA_PIPENAME`, or one for the run directory.
pub fn channel(variable: Option<String>, run_dir: &Path) -> PathBuf {
    let place = variable
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| run_dir.to_string_lossy().into_owned());
    pipe_name(&place).into()
}

/// Where the daemon would make its run directory: where the one of C is.
pub(crate) fn usual_run_dir() -> PathBuf {
    let root = install_root().unwrap_or(r"C:\");
    Path::new(root).join("tmp").join("netdata")
}

/// The directory that gives the channel its name, and that plugins keep their own pipes apart by. The daemon gives
/// something in `create`, and gets one that is made if need be; `netdatacli` only searches.
pub fn run_dir(environment: Option<&str>, create: Option<u32>) -> Option<PathBuf> {
    let named = environment.filter(|d| !d.is_empty()).map(PathBuf::from);
    if let Some(dir) = named.filter(|dir| dir.is_dir()) {
        return Some(dir);
    }
    let dir = usual_run_dir();
    if create.is_some() {
        // the check below tells whether it worked
        let _ = fs::create_dir_all(&dir);
    }
    dir.is_dir().then_some(dir)
}

/// What to do about a connection that was refused.
pub(crate) fn advice(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::PermissionDenied => {
            "Only administrators may do this: run it from a prompt that was opened with 'Run as administrator'."
        }
        _ => "Make sure the Netdata service is running.",
    }
}

pub(crate) struct Connection(File);

impl Connection {
    pub fn open(channel: &Path) -> io::Result<Self> {
        let start = Instant::now();
        loop {
            let opened = OpenOptions::new()
                .read(true)
                .write(true)
                // whoever has the pipe learns who asks, and cannot act in his name
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(channel);
            match opened {
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY.cast_signed())
                        && start.elapsed() < BUSY =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                opened => return opened.map(Self),
            }
        }
    }

    /// Sends a command, and gives the bytes of its answer.
    pub fn ask(&mut self, command: &str) -> io::Result<Vec<u8>> {
        let mut line = command.as_bytes().to_vec();
        line.push(END);
        self.0.write_all(&line)?;
        let mut answer = Vec::new();
        let mut buffer = vec![0; 64 * 1024];
        while !is_whole_answer(&answer) {
            match self.0.read(&mut buffer) {
                Ok(0) => break,
                Ok(size) => answer.extend_from_slice(buffer.get(..size).unwrap_or_default()),
                // the daemon ends
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => break,
                Err(e) => return Err(e),
            }
        }
        if is_whole_answer(&answer) {
            answer.pop();
        }
        Ok(answer)
    }
}
