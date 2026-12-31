// SPDX-License-Identifier: GPL-3.0-or-later
//! What every crate of the daemon shares: value types, the clock, and a lock that outlives a panic. No I/O, no globals.

#![forbid(unsafe_code)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod panics;
pub mod point;
pub mod storage_number;
pub mod types;

pub use panics::{lock, unless_panicked};
pub use point::StoragePoint;
pub use storage_number::{SnFlags, StorageNumber, StorageNumberTier1};
pub use types::{Algorithm, ChartType, DbMode};

/// Seconds since the epoch. Zero means "not set" wherever the C daemon uses it that way.
pub type Seconds = i64;
/// Microseconds since the epoch.
pub type Microseconds = u64;

/// The number of database tiers the daemon supports at most.
pub const STORAGE_TIERS: usize = 5;

/// The clock of the system. Zero when it stands before the epoch.
#[inline]
fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

#[inline]
pub fn now_s() -> Seconds {
    since_epoch().as_secs().cast_signed()
}

#[inline]
pub fn now_us() -> Microseconds {
    u64::try_from(since_epoch().as_micros()).unwrap_or(u64::MAX)
}
