// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic k=2 k-means, equal to dlib 19.24.8 bit for bit.
//!
//! C: `ml_kmeans_train()` in `ml/ml_kmeans.cc`. Do not reorder the arithmetic, and do not
//! use fused multiply-add or reductions that start from another value.

use nd_base::Seconds;

use crate::features::{DIMS, Sample};
use crate::model::{Model, mean_distance, model_time_clamped};
use crate::sort::unstable_sort_like_libstdcxx;

/// Euclidean distance, summed from zero in row order.
pub(crate) fn distance(a: &Sample, b: &Sample) -> f64 {
    let mut sum = 0.0;
    for i in 0..DIMS {
        let d = a[i] - b[i];
        sum += d * d;
    }
    sum.sqrt()
}

/// Dot product, starting from the first product.
fn dot(a: &Sample, b: &Sample) -> f64 {
    let mut sum = a[0] * b[0];
    for i in 1..DIMS {
        sum += a[i] * b[i];
    }
    sum
}

/// The first sample, and the one at the 99th percentile of squared distance from it.
fn initial_centers(samples: &[Sample]) -> [Sample; 2] {
    #[derive(Clone, Copy)]
    struct Candidate {
        index: usize,
        dist: f64,
    }

    let first = samples[0];
    let first_sq = dot(&first, &first);
    let mut candidates: Vec<Candidate> = samples
        .iter()
        .enumerate()
        .map(|(index, sample)| {
            let dist = first_sq + dot(sample, sample) - 2.0 * dot(sample, &first);
            // A distance that is infinite or NaN leaves the candidate pointing at the
            // first sample.
            if dist < f64::INFINITY {
                Candidate { index, dist }
            } else {
                Candidate {
                    index: 0,
                    dist: f64::INFINITY,
                }
            }
        })
        .collect();

    unstable_sort_like_libstdcxx(&mut candidates, |a, b| a.dist < b.dist);

    let n = samples.len() as f64;
    let pick = (n - n * 0.01 - 1.0).max(0.0) as usize;
    [first, samples[candidates[pick].index]]
}

/// Lloyd's algorithm, until no assignment changes or `max_iters` rounds.
fn find_clusters(centers: &mut [Sample; 2], samples: &[Sample], max_iters: u32) {
    // 2 means not assigned yet.
    let mut assignments = vec![2u8; samples.len()];

    let mut changed = true;
    let mut iter = 0;
    while changed && iter < max_iters {
        iter += 1;
        changed = false;
        let mut counts = [0usize; 2];

        for (sample, assigned) in samples.iter().zip(&mut assignments) {
            let mut best_dist = f64::MAX;
            let mut best = 0;
            for (c, center) in centers.iter().enumerate() {
                let dist = distance(center, sample);
                if dist < best_dist {
                    best_dist = dist;
                    best = c;
                }
            }

            if usize::from(*assigned) != best {
                changed = true;
                *assigned = best as u8;
            }
            counts[best] += 1;
        }

        // An empty cluster keeps a center of zeros.
        *centers = [[0.0; DIMS]; 2];
        for (sample, &assigned) in samples.iter().zip(&assignments) {
            for (sum, value) in centers[usize::from(assigned)].iter_mut().zip(sample) {
                *sum += value;
            }
        }

        for (center, count) in centers.iter_mut().zip(counts) {
            if count == 0 {
                continue;
            }
            let scale = 1.0 / count as f64;
            for value in center {
                *value *= scale;
            }
        }
    }
}

impl Model {
    /// Trains a model on `samples`, queried over `after..before`.
    ///
    /// `max_iters` bounds the Lloyd rounds. `None` for fewer than 2 samples.
    pub fn train(
        samples: &[Sample],
        max_iters: u32,
        after: Seconds,
        before: Seconds,
    ) -> Option<Self> {
        if samples.len() < 2 {
            return None;
        }

        let mut centers = initial_centers(samples);
        find_clusters(&mut centers, samples, max_iters);

        let mut min_dist = f64::MAX;
        let mut max_dist = 0.0;
        for sample in samples {
            let dist = mean_distance(&centers, sample);
            if dist < min_dist {
                min_dist = dist;
            }
            if dist > max_dist {
                max_dist = dist;
            }
        }

        Some(Self {
            centers,
            min_dist,
            max_dist,
            after: model_time_clamped(after),
            before: model_time_clamped(before),
        })
    }
}
