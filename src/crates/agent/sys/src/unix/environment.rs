// SPDX-License-Identifier: GPL-3.0-or-later
//! What a process has from a caller who may be hostile.

use std::io;

/// Removes every variable of the environment. It removes nothing and fails unless the process has one thread, since
/// another one could be reading them.
pub fn clear_environment() -> io::Result<()> {
    if !crate::system::is_single_threaded() {
        return Err(io::Error::other("the process has other threads"));
    }
    // SAFETY: there is no other thread, and the standard library copies what it reads: nobody holds a pointer into
    // the environment.
    unsafe { crate::system::clear_environment() }
}
