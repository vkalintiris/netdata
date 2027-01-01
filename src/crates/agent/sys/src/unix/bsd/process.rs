// SPDX-License-Identifier: GPL-3.0-or-later
//! This process: its environment, the rights of its file, its name.

use std::ffi::CStr;
use std::io;

/// # Safety
///
/// Nobody reads the environment meanwhile.
pub(crate) unsafe fn clear_environment() -> io::Result<()> {
    for (name, _) in std::env::vars_os() {
        // SAFETY: the caller vouches for it. A name of `vars_os` is not empty and has no `=` but as its first byte.
        unsafe { remove(&name) }?;
    }
    match std::env::vars_os().next() {
        None => Ok(()),
        Some(_) => Err(io::Error::other("a variable stays in the environment")),
    }
}

/// # Safety
///
/// Nobody reads the environment meanwhile.
unsafe fn remove(name: &std::ffi::OsStr) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(name.as_bytes())?;
    // not `remove_var` of the standard library, which panics at a name that is refused
    // SAFETY: the caller vouches for it, and the name ends in zero.
    match unsafe { libc::unsetenv(name.as_ptr()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Whether the program got rights from its file that its caller may not have: setuid or setgid.
pub fn has_rights_of_its_file() -> bool {
    // SAFETY: always safe to call.
    unsafe { libc::issetugid() != 0 }
}

/// For the tests: here the standard library has named the thread already.
#[cfg(test)]
pub(crate) fn name_for_test(_: &str) {}

/// The name of a thread that has none of its own, as on Linux. Async-signal-safe.
pub(crate) fn program_name() -> &'static str {
    // SAFETY: the name is null or ends in zero. It is set before main(), and nothing here sets another.
    unsafe {
        let name = libc::getprogname();
        if name.is_null() {
            return "";
        }
        CStr::from_ptr(name).to_str().unwrap_or("")
    }
}

/// How readily the kernel ends this process when memory runs out: it has no such score.
pub fn oom_score() -> Option<i64> {
    None
}

pub fn set_oom_score(_score: i64) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
