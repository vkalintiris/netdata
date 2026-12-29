// SPDX-License-Identifier: GPL-3.0-or-later
//! The methods that keep every value of a row. C: `median.h`, `percentile.h`, `trimmed_mean.h` and
//! `libnetdata/statistical/statistical.c`.

use std::cmp::Ordering;

/// What to compute from the sorted values of a row. The number is the share asked for, 0 to 1.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Reduction {
    /// Median of the values whose distance from both ends of the range is at least this share of the range.
    Median(f64),
    /// Mean of this share of the values, from the low end, or from the high end if any is negative.
    Percentile(f64),
    /// Mean of this share of the values, taken from the middle.
    TrimmedMean(f64),
}

/// The order of `qsort_compare()`: NaN first, both infinities last.
fn order(a: &f64, b: &f64) -> Ordering {
    let rank = |v: &f64| (!v.is_nan(), v.is_infinite());
    match rank(a).cmp(&rank(b)) {
        Ordering::Equal if a.is_finite() => a.partial_cmp(b).unwrap_or(Ordering::Equal),
        other => other,
    }
}

impl Reduction {
    /// Sorts `series`, which is not empty, and reduces it. The result may be not finite.
    pub(crate) fn reduce(self, series: &mut [f64]) -> f64 {
        if let &mut [only] = series {
            return only;
        }
        series.sort_by(order);
        match self {
            Self::Median(share) => trimmed_median(series, share),
            Self::Percentile(share) => mean_of_share(series, share, false),
            Self::TrimmedMean(share) => mean_of_share(series, share, true),
        }
    }
}

fn trimmed_median(series: &[f64], share: f64) -> f64 {
    let last = series.len() - 1;
    let (mut start, mut end) = (0, last);

    if share > 0.0 {
        let (min, max) = (series[0], series[last]);
        let delta = (max - min) * share;
        let (wanted_min, wanted_max) = (min + delta, max - delta);

        start = series
            .iter()
            .position(|&v| v >= wanted_min)
            .unwrap_or(series.len());
        // the last value after `start` that is low enough; a bound that is not a number fits none
        if let Some(above) = series.get(start + 1..) {
            end = above
                .iter()
                .rposition(|&v| v <= wanted_max)
                .map_or(start, |i| start + 1 + i);
        }
    }

    if start == end {
        series[start]
    } else {
        median(series.get(start..=end).unwrap_or_default())
    }
}

/// `percentile_on_sorted_series()` at one half.
fn median(series: &[f64]) -> f64 {
    match series {
        [] => f64::NAN,
        [only] => *only,
        _ => {
            let index = 0.5 * (series.len() - 1) as f64;
            let low = index.floor() as usize;
            let high = index.ceil() as usize;
            if low == high || (index - low as f64).abs() < 0.0000001 {
                series[low]
            } else {
                series[low] + (index - low as f64) * (series[high] - series[low])
            }
        }
    }
}

/// The mean of a share of at least two sorted values, where a fraction of a value weighs in its neighbours.
fn mean_of_share(series: &[f64], share: f64, centered: bool) -> f64 {
    let available = series.len();
    let (min, max) = (series[0], series[available - 1]);
    if min == max {
        return min;
    }

    let used = ((available as f64 * share) as usize).max(1);
    let used_share = used as f64 / available as f64;
    let delta = share - used_share;

    let (mut interpolated_weight, mut last_weight) = (0.0, 0.0);
    if delta > 0.0 {
        let one_slot = (used + 1) as f64 / available as f64 - used_share;
        interpolated_weight = delta / one_slot;
        last_weight = 1.0 - interpolated_weight;
    }

    let margin = if centered { (available - used) / 2 } else { 0 } as isize;
    let used_slots = used as isize;
    let (start, step) = if min >= 0.0 && max >= 0.0 {
        (margin, 1)
    } else {
        (available as isize - 1 - margin, -1)
    };
    let stop = start + step * used_slots;
    let at = |slot: isize| series[slot as usize];

    let mut value = 0.0;
    let mut slot = start;
    while slot != stop {
        value += at(slot);
        slot += step;
    }

    let mut counted = used;
    if interpolated_weight > 0.0 && stop >= 0 && stop < available as isize {
        value += at(stop) * interpolated_weight;
        value += at(stop - step) * last_weight;
        counted += 1;
    }

    value / counted as f64
}
