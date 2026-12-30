// SPDX-License-Identifier: GPL-3.0-or-later
//! Raw values to feature vectors: diff, smooth, lag.
//!
//! C: `ml_features_preprocess()` and `ml_features_preprocess_predict()` in `ml/ml_features.cc`.

/// The number of values in a feature vector.
pub(crate) const DIMS: usize = 6;

/// One feature vector: a value and up to 5 lagged values. Entries past the lag are zero.
pub type Sample = [f64; DIMS];

const MAX_DIFF: usize = 1;
const MAX_SMOOTH: usize = 5;
const MAX_LAG: usize = DIMS - 1;

/// The most raw values one prediction can need.
pub const MAX_PREDICT_VALUES: usize = MAX_DIFF + MAX_SMOOTH + MAX_LAG;

/// The effective smoothing window of a chart.
///
/// Charts collected less often than the profile's default are not smoothed.
///
/// C: `ml_dimension_smoothing_window()` in `ml/ml.cc`.
pub fn smoothing_window(
    chart_update_every: u32,
    profile_update_every: u32,
    max_samples_to_smooth: usize,
) -> usize {
    if chart_update_every > profile_update_every {
        1
    } else {
        max_samples_to_smooth.max(1)
    }
}

/// The numbers that decide which sampled training vectors are kept.
///
/// C draws `max training vectors` numbers once at startup (`ml_init()`) and reuses them for
/// every training. The length of the mask is therefore the training vector target.
#[derive(Debug, Clone)]
pub struct SamplingMask(Box<[u32]>);

impl SamplingMask {
    /// A random mask for a target of `max_training_vectors`.
    pub fn random(max_training_vectors: usize) -> Self {
        let mut rng = fastrand::Rng::new();
        Self(
            (0..max_training_vectors.max(1))
                .map(|_| rng.u32(..))
                .collect(),
        )
    }

    /// A mask with known numbers. `None` when there are none.
    pub fn from_numbers(numbers: Vec<u32>) -> Option<Self> {
        (!numbers.is_empty()).then(|| Self(numbers.into_boxed_slice()))
    }

    /// The training vector target.
    pub fn target(&self) -> usize {
        self.0.len()
    }

    fn keeps(&self, index: usize, cutoff: u32) -> bool {
        self.0[index % self.0.len()] <= cutoff
    }
}

/// How raw values become feature vectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeatureShape {
    diff: usize,
    smooth: usize,
    lag: usize,
}

impl FeatureShape {
    /// `diff` is 0 or 1, `smooth` is the window (0 means 1, at most 5) and `lag` is at
    /// most 5. These are the ranges the C configuration clamps to. `None` outside them.
    pub fn new(diff: usize, smooth: usize, lag: usize) -> Option<Self> {
        (diff <= MAX_DIFF && smooth <= MAX_SMOOTH && lag <= MAX_LAG).then(|| Self {
            diff,
            smooth: smooth.max(1),
            lag,
        })
    }

    /// The fewest raw values that give one vector, and what one prediction takes.
    pub fn required_values(&self) -> usize {
        self.diff + self.smooth + self.lag
    }

    /// The share of the vectors of `values` raw values that `target` asks to keep.
    ///
    /// C: `ml_dimension_train_model()` in `ml/ml.cc`.
    fn sampling_ratio(&self, values: usize, target: usize) -> f64 {
        let mut expected = values;
        if self.diff > 0 {
            expected -= 1;
        }
        if self.smooth > 1 {
            expected = expected - self.smooth + 1;
        }
        expected -= self.lag;

        if expected > target {
            target as f64 / expected as f64
        } else {
            1.0
        }
    }

    /// Builds the training vectors of `values` into `out`, sampled down to about the
    /// target of `mask`. `values` is used as scratch space and left modified.
    ///
    /// Fewer than [`Self::required_values`] values give no vectors.
    pub fn training_samples(&self, values: &mut [f64], mask: &SamplingMask, out: &mut Vec<Sample>) {
        out.clear();
        if values.len() < self.required_values() {
            return;
        }

        let ratio = self.sampling_ratio(values.len(), mask.target());
        self.diff_and_smooth(values);

        let count = values.len() - self.diff - self.smooth + 1 - self.lag;
        // Truncation, as the C conversion to uint32_t does.
        let cutoff = (f64::from(u32::MAX) * ratio) as u32;
        out.reserve(count);
        out.extend(
            (0..count)
                .filter(|&i| mask.keeps(i, cutoff))
                .map(|i| self.lagged(&values[i..])),
        );
    }

    /// Builds the vector of the newest values, oldest first. `values` is used as scratch
    /// space and left modified. It should hold [`Self::required_values`] values; `None` when
    /// it holds fewer. Does not allocate.
    pub fn prediction_sample(&self, values: &mut [f64]) -> Option<Sample> {
        if values.len() < self.required_values() {
            return None;
        }

        self.diff_and_smooth(values);
        Some(self.lagged(values))
    }

    fn lagged(&self, values: &[f64]) -> Sample {
        let mut sample = [0.0; DIMS];
        sample[..=self.lag].copy_from_slice(&values[..=self.lag]);
        sample
    }

    fn diff_and_smooth(&self, x: &mut [f64]) {
        let n = x.len();

        if self.diff > 0 {
            for i in 0..n - self.diff {
                x[i] = x[i + self.diff] - x[i];
            }
            x[n - self.diff..].fill(0.0);
        }

        // A running sum in place. It is not a no-op for a window of 1, because the sum
        // keeps rounding residue.
        let w = self.smooth;
        let mut sum = 0.0;
        for &value in &x[..w - 1] {
            sum += value;
        }
        for i in w - 1..n - self.diff {
            sum += x[i];
            let previous = x[i - (w - 1)];
            x[i - (w - 1)] = sum / w as f64;
            sum -= previous;
        }
        // Without diff this also zeroes the last smoothed value, as C does.
        x[n - w..].fill(0.0);
    }
}
