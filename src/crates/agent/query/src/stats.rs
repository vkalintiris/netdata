// SPDX-License-Identifier: GPL-3.0-or-later
//! The running totals of stored points that the answers report.

use nd_base::StoragePoint;

/// What C keeps in a `STORAGE_POINT` used as an accumulator. With no points, `min` and `max` of totals of stored
/// points are NaN (the answers write null) and those of view statistics are 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    pub min: f64,
    pub max: f64,
    pub sum: f64,
    pub count: u64,
    pub anomaly_count: u64,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            min: f64::NAN,
            max: f64::NAN,
            ..Self::ZERO
        }
    }
}

impl Stats {
    pub(crate) const ZERO: Self = Self {
        min: 0.0,
        max: 0.0,
        sum: 0.0,
        count: 0,
        anomaly_count: 0,
    };

    pub(crate) fn of(point: &StoragePoint) -> Self {
        Self {
            min: point.min,
            max: point.max,
            sum: point.sum,
            count: u64::from(point.count),
            anomaly_count: u64::from(point.anomaly_count),
        }
    }

    /// Adds another total. Empty ones and gaps add nothing.
    pub fn merge(&mut self, other: &Self) {
        if self.count == 0 {
            *self = *other;
        } else if other.count != 0 && other.sum.is_finite() {
            if other.min < self.min {
                self.min = other.min;
            }
            if other.max > self.max {
                self.max = other.max;
            }
            self.sum += other.sum;
            self.count += other.count;
            self.anomaly_count += other.anomaly_count;
        }
    }

    /// What `anomaly_count` is in the statistics of an answer: the sum of the anomaly rates of its rows, times 10.
    /// [`Column::view_anomaly_rate`](crate::Column::view_anomaly_rate) is the way back.
    pub(crate) fn count_of_rates(sum: f64) -> u64 {
        // rounded as C does it
        (sum * 1000.0 / 100.0) as u64
    }

    pub(crate) fn make_positive(&mut self) {
        if self.count != 0 && self.sum.is_finite() {
            (self.sum, self.min, self.max) = (self.sum.abs(), self.min.abs(), self.max.abs());
            if self.min > self.max {
                std::mem::swap(&mut self.min, &mut self.max);
            }
        }
    }

    pub fn average(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum / self.count as f64
        }
    }

    /// The share of anomalous samples, 0 to 100.
    pub fn anomaly_rate(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.anomaly_count as f64 * 100.0 / self.count as f64
        }
    }

    /// The share of this in the sum of `total`, 0 to 100; 0 when the total is not positive.
    pub fn contribution(&self, total: &Self) -> f64 {
        if total.sum > 0.0 {
            self.sum * 100.0 / total.sum
        } else {
            0.0
        }
    }
}
