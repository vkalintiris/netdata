// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of the clock of the kernel: `adjtimex()`, or `ntp_adjtime()`.

use std::io;

use crate::ClockState;

/// Reads the state of the clock, without changing it.
pub fn clock_state() -> io::Result<ClockState> {
    // SAFETY: `timex` is plain numbers, for which zero is valid
    let mut buffer: libc::timex = unsafe { std::mem::zeroed() };
    // SAFETY: the pointer is to a `timex` of ours; no mode bit is set, so the clock is only read
    let state = unsafe { crate::system::adjtimex(&raw mut buffer) };
    if state < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ClockState {
        synchronized: state != libc::TIME_ERROR,
        status: buffer.status,
        offset: buffer.offset,
    })
}
