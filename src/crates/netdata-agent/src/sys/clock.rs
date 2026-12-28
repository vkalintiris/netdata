// SPDX-License-Identifier: GPL-3.0-or-later
//! The clocks of the Agent: `src/libnetdata/clocks/clocks.c`. The caller may hold any lock: none is taken.

unsafe extern "C" {
    /// The time of day: microseconds since 1970. People and other programs can set it, also back.
    pub fn now_realtime_usec() -> u64;

    /// Microseconds since some moment. It never goes back, and may stand still while the computer sleeps.
    pub fn now_monotonic_usec() -> u64;
}
