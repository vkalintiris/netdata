// SPDX-License-Identifier: GPL-3.0-or-later
//! What Windows does in another way than Linux and FreeBSD. What differs between all systems is in [`crate::system`].

use std::{
    io,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant},
};

use user_names::KeptNames;

pub use nd_sys::windows::processor_time;

/// Microseconds of a clock that nobody sets. Never zero, which stands for no time.
pub fn now() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    (Duration::from_secs(1) + START.elapsed()).as_micros() as u64
}

/// Whether the error of a question about a process says that it is gone.
pub fn is_gone(error: &io::Error) -> bool {
    /// `ERROR_INVALID_PARAMETER`, which Windows says of an id that no process has.
    const NO_SUCH_ID: i32 = 87;
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(NO_SUCH_ID)
}

/// The path in an argument of a process.
pub fn path_of(argument: &[u8]) -> PathBuf {
    String::from_utf8_lossy(argument).into_owned().into()
}

/// The names of the groups of users. None where users are in no groups that processes have.
pub fn group_names(_host_prefix: &Path) -> Option<KeptNames> {
    None
}

/// The directory that the names of pipes are made from. Whoever starts us has all of our rights himself, so there is
/// nothing to check.
#[derive(Clone, Debug)]
pub struct Directory {
    /// As it was given: a hash of this text is in the names.
    pub path: String,
}

impl Directory {
    pub fn open(path: &Path) -> io::Result<Self> {
        let path = path.to_str().ok_or(io::ErrorKind::InvalidFilename)?;
        Ok(Self { path: path.into() })
    }
}
