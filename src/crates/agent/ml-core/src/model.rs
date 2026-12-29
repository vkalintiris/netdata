// SPDX-License-Identifier: GPL-3.0-or-later
//! A trained model and its anomaly score.
//!
//! C: `ml_kmeans_inlined_t` and `ml_kmeans_anomaly_score()` in `ml/ml_kmeans.h` and
//! `ml/ml_kmeans.cc`.

use crate::features::Sample;
use crate::kmeans::distance;

/// A spread below this share of `max_dist` is rounding only.
const FLAT_RELATIVE_SPREAD: f64 = 1e-9;

/// A k=2 model. There are many per dimension, so it stays at 120 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Model {
    /// The two cluster centers.
    pub centers: [Sample; 2],
    /// The smallest mean distance of a training vector to the two centers.
    pub min_dist: f64,
    /// The largest such distance.
    pub max_dist: f64,
    /// Start of the training query, in Unix seconds. Widen before subtracting.
    pub after: u32,
    /// End of the training query.
    pub before: u32,
}

const _: () = assert!(size_of::<Model>() == 120);

/// The time of a model read from ml.db or a child. `None` when a model cannot hold it.
pub fn model_time_from_i64(t: i64) -> Option<u32> {
    u32::try_from(t).ok()
}

/// The time of a locally trained model, which cannot be refused.
pub fn model_time_clamped(t: i64) -> u32 {
    t.clamp(0, i64::from(u32::MAX)) as u32
}

/// The mean distance of a vector to the two centers, summed from zero.
pub(crate) fn mean_distance(centers: &[Sample; 2], sample: &Sample) -> f64 {
    let mut sum = 0.0;
    for center in centers {
        sum += distance(center, sample);
    }
    sum / 2.0
}

impl Model {
    /// The anomaly score of `sample`, from 0 to 100.
    ///
    /// `None` means the model abstains: it is flat, so it has no usable scale, or the score
    /// is not a number.
    pub fn score(&self, sample: &Sample) -> Option<f64> {
        let spread = self.max_dist - self.min_dist;
        if self.max_dist == self.min_dist
            || (spread > 0.0 && spread < FLAT_RELATIVE_SPREAD * self.max_dist.abs())
        {
            return None;
        }

        // Flat models were once stored as (0, DBL_MIN).
        if self.min_dist == 0.0 && self.max_dist == f64::MIN_POSITIVE {
            return None;
        }

        let score = 100.0 * ((mean_distance(&self.centers, sample) - self.min_dist) / spread).abs();
        if score.is_nan() {
            None
        } else if score > 100.0 {
            Some(100.0)
        } else {
            Some(score)
        }
    }
}
