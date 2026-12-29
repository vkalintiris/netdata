// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{Seconds, SnFlags};

/// One point of a metric, original or aggregated, as storage engines return it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StoragePoint {
    pub min: f64,
    pub max: f64,
    /// Divided by `count` it gives the average.
    pub sum: f64,
    pub start_time: Seconds,
    pub end_time: Seconds,
    /// How many collected points this one stands for.
    pub count: u32,
    pub anomaly_count: u32,
    pub flags: SnFlags,
}

impl StoragePoint {
    pub const UNSET: Self = Self {
        min: f64::NAN,
        max: f64::NAN,
        sum: f64::NAN,
        start_time: 0,
        end_time: 0,
        count: 0,
        anomaly_count: 0,
        flags: SnFlags::NONE,
    };
}
