// SPDX-License-Identifier: GPL-3.0-or-later
//! The environment belongs to the caller, who may be hostile, while this runs as root.

use std::ffi::OsString;

/// Takes the value of the one variable that this program needs, and removes them all, so that no library follows another
/// one. For example the standard library takes the size of threads from `RUST_MIN_STACK`.
///
/// It must be the first thing that `main` does. `None` if the environment could not be cleared.
pub fn take(name: &str) -> Option<OsString> {
    let value = std::env::var_os(name).unwrap_or_default();
    // SAFETY: `main` calls this before anything else, so there is no other thread, and nobody holds a pointer into the
    // environment: `value` is a copy.
    unsafe { nix::env::clearenv() }.ok()?;
    Some(value)
}
