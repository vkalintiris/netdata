// SPDX-License-Identifier: GPL-3.0-or-later
//! What a process has from a caller who may be hostile.

use std::io;

/// Removes every variable of the environment. It removes nothing and fails unless the process has one thread, since
/// another one could be reading them.
pub fn clear_environment() -> io::Result<()> {
    if std::fs::read_dir("/proc/self/task")?.count() != 1 {
        return Err(io::Error::other("the process has other threads"));
    }
    // SAFETY: there is no other thread, and the standard library copies what it reads: nobody holds a pointer into
    // the environment.
    match unsafe { libc::clearenv() } {
        0 => Ok(()),
        _ => Err(io::Error::other("clearenv() failed")),
    }
}

/// Whether the program got rights from its file that its caller may not have: setuid, setgid or capabilities.
pub fn has_rights_of_its_file() -> bool {
    #[cfg(target_os = "linux")]
    // SAFETY: always safe to call.
    return unsafe { libc::getauxval(libc::AT_SECURE) } != 0;
    #[cfg(target_os = "freebsd")]
    // SAFETY: always safe to call.
    return unsafe { libc::issetugid() } != 0;
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    {
        use nix::unistd::{getegid, geteuid, getgid, getuid};
        getuid() != geteuid() || getgid() != getegid()
    }
}
