// SPDX-License-Identifier: GPL-3.0-or-later
//! The clocks of the Agent. A test of the Agent can set them, so code of the Agent reads no other ones.
use crate::sys::clock as sys;

/// The time of day: microseconds since 1970. Somebody can set it, also back.
pub fn time_of_day_us() -> u64 {
    // SAFETY: it has no conditions.
    unsafe { sys::now_realtime_usec() }
}

/// Microseconds since some moment. It never goes back, and may stand still while the computer sleeps.
pub fn monotonic_us() -> u64 {
    // SAFETY: it has no conditions.
    unsafe { sys::now_monotonic_usec() }
}
