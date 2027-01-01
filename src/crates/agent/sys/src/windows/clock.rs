// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of the clock.

use std::io;

use crate::ClockState;

/// The kernel has no state of the clock to tell: a service sets it, and knows by itself how good it is.
pub fn clock_state() -> io::Result<ClockState> {
    Err(io::ErrorKind::Unsupported.into())
}
