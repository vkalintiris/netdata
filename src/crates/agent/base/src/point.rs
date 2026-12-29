// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{Seconds, SnFlags};

/// One point of a metric, original or aggregated, as storage engines return it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StoragePoint {
    pub min: f64,
    pub max: f64,
    /// Divided by `count` it gives the average.
    pub sum: f64,
    /// The counter at the end of the point. NaN unless `flags` has [`SnFlags::COUNTER_VALUE_VALID`].
    pub counter: f64,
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
        counter: f64::NAN,
        start_time: 0,
        end_time: 0,
        count: 0,
        anomaly_count: 0,
        flags: SnFlags::NONE,
    };

    /// A slot without a value.
    pub const GAP: Self = Self {
        count: 1,
        ..Self::UNSET
    };

    /// Advances `counter` over this point, a rate held for `duration` (C: `storage_counter_fold`). False when the
    /// counter cannot be followed; it is then left as it was, or at zero after a reset.
    ///
    /// Counter pages keep magnitudes, so they are read with `positive`. A counter made from the rates of an ordinary page
    /// keeps their sign unless absolute values were asked for.
    pub fn advance_counter(&self, counter: &mut f64, duration: Seconds, positive: bool) -> bool {
        if self.flags.contains(SnFlags::RESET) {
            *counter = 0.0;
        }
        if self.sum.is_nan() {
            return !self.flags.contains(SnFlags::COUNTER_INVALID);
        }
        if self
            .flags
            .intersects(SnFlags::COUNTER_INVALID.with(SnFlags::COUNT_UNKNOWN))
            || self.count == 0
            || duration <= 0
        {
            return false;
        }
        let sum = if positive { self.sum.abs() } else { self.sum };
        let result = *counter + sum / f64::from(self.count) * duration as f64;
        // an infinite sum, mean or product ends up here too
        if !result.is_finite() {
            return false;
        }
        *counter = result;
        true
    }
}
