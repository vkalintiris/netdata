// SPDX-License-Identifier: GPL-3.0-or-later
//! How much the system slows down because it is hot, as macOS tells all programs: `libkern/OSThermalNotification.h`.

use std::ffi::{CStr, c_char, c_int};
use std::io;

/// `kOSThermalNotificationPressureLevelName`.
const PRESSURE_LEVEL: &CStr = c"com.apple.system.thermalpressurelevel";

unsafe extern "C" {
    // `notify.h`
    fn notify_register_check(name: *const c_char, token: *mut c_int) -> u32;
    fn notify_get_state(token: c_int, state: *mut u64) -> u32;
    fn notify_cancel(token: c_int) -> u32;
}

/// `OSThermalPressureLevel`, as macOS has it and not iOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressure {
    Nominal,
    Moderate,
    Heavy,
    Trapping,
    Sleeping,
    /// A level that is newer than this program.
    Unknown,
}

impl Pressure {
    fn of(level: u64) -> Self {
        match level {
            0 => Self::Nominal,
            1 => Self::Moderate,
            2 => Self::Heavy,
            3 => Self::Trapping,
            4 => Self::Sleeping,
            _ => Self::Unknown,
        }
    }
}

/// The thermal pressure. Any user may ask for it.
pub struct ThermalPressure {
    token: c_int,
}

fn check(status: u32) -> io::Result<()> {
    match status {
        0 => Ok(()),
        status => Err(io::Error::other(format!(
            "macOS does not tell its thermal pressure: notify(3) gives the status {status}"
        ))),
    }
}

impl ThermalPressure {
    pub fn open() -> io::Result<Self> {
        let mut token = 0;
        // SAFETY: the name ends in zero, and there is a place for the token
        check(unsafe { notify_register_check(PRESSURE_LEVEL.as_ptr(), &raw mut token) })?;
        Ok(Self { token })
    }

    pub fn now(&self) -> io::Result<Pressure> {
        let mut level = 0;
        // SAFETY: the token is ours, and there is a place for the level
        check(unsafe { notify_get_state(self.token, &raw mut level) })?;
        Ok(Pressure::of(level))
    }
}

impl Drop for ThermalPressure {
    fn drop(&mut self) {
        // SAFETY: the token is ours, and nobody uses it after this
        unsafe { notify_cancel(self.token) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_tells_its_pressure() {
        let now = ThermalPressure::open().unwrap().now().unwrap();
        assert_ne!(now, Pressure::Unknown);
    }
}
