// SPDX-License-Identifier: GPL-3.0-or-later
//! What the program asks of Unix; `windows.rs` has the same names.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd as _, BorrowedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use nd_text::uuid::{parse, unparse_lower_compact};
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::time::{ClockId, clock_gettime};

pub(crate) use crate::local::run as run_local;

/// What the help says about this system.
pub(crate) const HELP_NOTE: &str = "";

/// The standard input, read with a limit on the wait.
pub(crate) struct Stdin(io::Stdin);

impl Stdin {
    pub(crate) fn new() -> Self {
        Self(io::stdin())
    }

    /// Reads into `room`, waiting at most `idle`, or for as long as it takes. `None` when nothing came in time,
    /// `Some(0)` at the end.
    pub(crate) fn read_within(
        &mut self,
        room: &mut [u8],
        idle: Option<Duration>,
    ) -> io::Result<Option<usize>> {
        loop {
            if !wait(self.0.as_fd(), idle)? {
                return Ok(None);
            }
            // past the buffer of `Stdin`, which `poll` cannot see into
            match nix::unistd::read(self.0.as_fd(), room) {
                Ok(n) => return Ok(Some(n)),
                Err(Errno::EINTR | Errno::EAGAIN) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// True when a read of `fd` will not block: there is data, or an end or error to learn of.
fn wait(fd: BorrowedFd<'_>, idle: Option<Duration>) -> io::Result<bool> {
    let timeout = idle.map_or(PollTimeout::NONE, |d| {
        PollTimeout::try_from(d).unwrap_or(PollTimeout::MAX)
    });
    let mut fds = [PollFd::new(fd, PollFlags::POLLIN)];
    loop {
        match poll(&mut fds, timeout) {
            Ok(n) => return Ok(n > 0),
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// What a line says: all of it.
pub(crate) fn text_of_line(line: &[u8]) -> &[u8] {
    line
}

/// What the number of an error of Unix means, as scripts give it in `ERRNO`.
pub(crate) fn errno_description(errno: i32) -> Option<String> {
    let text = io::Error::from_raw_os_error(errno).to_string();
    let description = text.rsplit_once(" (os error ").map_or(&*text, |t| t.0);
    Some(description.to_owned())
}

/// The value of `--name=value`, when `argument` is that option.
pub(crate) fn value_of(argument: &OsStr, name: &str) -> Option<OsString> {
    let value = argument.as_bytes().strip_prefix(name.as_bytes())?;
    Some(OsString::from_vec(value.to_vec()))
}

/// A path of the command line as the system takes it.
pub(crate) fn file_path(path: &OsStr) -> PathBuf {
    PathBuf::from(path)
}

pub(crate) const MACHINE_ID_FROM: &str = "/etc/machine-id";
pub(crate) const BOOT_ID_FROM: &str = "/proc/sys/kernel/random/boot_id";

fn id_in(path: &str) -> Option<String> {
    let text = std::fs::read_to_string(Path::new(path)).ok()?;
    parse(text.trim()).map(|id| unparse_lower_compact(&id))
}

pub(crate) fn machine_id() -> Option<String> {
    id_in(MACHINE_ID_FROM)
}

pub(crate) fn boot_id() -> Option<String> {
    id_in(BOOT_ID_FROM)
}

pub(crate) fn hostname() -> io::Result<OsString> {
    Ok(nix::unistd::gethostname()?)
}

/// Microseconds of the monotonic clock.
pub(crate) fn monotonic_us() -> u64 {
    clock_gettime(ClockId::CLOCK_MONOTONIC).map_or(0, |t| {
        u64::try_from(t.tv_sec() * 1_000_000 + t.tv_nsec() / 1_000).unwrap_or(0)
    })
}
