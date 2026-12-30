// SPDX-License-Identifier: GPL-3.0-or-later
//! Value types shared by every crate of the daemon. No I/O, no locks, no globals.

#![forbid(unsafe_code)]

pub mod point;
pub mod storage_number;
pub mod types;

pub use point::StoragePoint;
pub use storage_number::{SnFlags, StorageNumber, StorageNumberTier1};
pub use types::{Algorithm, ChartType, DbMode};

/// Seconds since the epoch. Zero means "not set" wherever the C daemon uses it that way.
pub type Seconds = i64;
/// Microseconds since the epoch.
pub type Microseconds = u64;

/// The number of database tiers the daemon supports at most.
pub const STORAGE_TIERS: usize = 5;
