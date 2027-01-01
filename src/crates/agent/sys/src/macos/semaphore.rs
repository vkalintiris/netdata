// SPDX-License-Identifier: GPL-3.0-or-later
//! The figures of the System V semaphores.

use std::io;

use super::sysctl;

/// The arrays of semaphores that exist, and the semaphores in them: the kernel does not tell.
pub fn semaphores_used() -> io::Result<(u64, u64)> {
    Err(io::ErrorKind::Unsupported.into())
}

/// The most arrays of semaphores, and the most semaphores.
pub fn semaphore_limits() -> io::Result<(u64, u64)> {
    let limit = |name| sysctl::number(name).ok_or(io::ErrorKind::Unsupported);
    Ok((limit(c"kern.sysv.semmni")?, limit(c"kern.sysv.semmns")?))
}
