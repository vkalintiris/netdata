// SPDX-License-Identifier: GPL-3.0-or-later
//! The two-sample Kolmogorov-Smirnov test as metric correlations run it: on the differences between
//! consecutive rows, so that what is compared is how the metric moves, not its level.
//! C: `kstwo()` and `ks_2samp()` of `weights.c`.

use crate::ksdist;

/// Differences are compared as integers with this many steps per unit.
const SCALE: f64 = 100_000.0;

/// The differences of one window, kept from one metric to the next.
#[derive(Default)]
pub(crate) struct Samples {
    baseline: Vec<i64>,
    highlight: Vec<i64>,
}

fn differences(values: impl Iterator<Item = f64>, out: &mut Vec<i64>) {
    out.clear();
    let mut previous = None;
    for value in values {
        if let Some(previous) = previous.replace(value) {
            let difference: f64 = previous - value;
            out.push((difference * SCALE) as i64);
        }
    }
    out.sort_unstable();
}

impl Samples {
    /// The probability that both windows are samples of the same distribution; `None` when a window
    /// has fewer than two rows. The baseline is `2^shifts` times as long as the highlight.
    pub(crate) fn probability(
        &mut self,
        baseline: impl Iterator<Item = f64>,
        highlight: impl Iterator<Item = f64>,
        shifts: u32,
    ) -> Option<f64> {
        differences(baseline, &mut self.baseline);
        differences(highlight, &mut self.highlight);
        sorted_probability(&self.baseline, &self.highlight, shifts)
    }
}

pub(crate) fn sorted_probability(baseline: &[i64], highlight: &[i64], shifts: u32) -> Option<f64> {
    let multiplier = 1_i64.checked_shl(shifts).filter(|m| *m > 0)?;
    let first = *baseline.first()?;
    if highlight.is_empty() {
        return None;
    }

    // how many of each sample are not larger than a key; the keys come in order
    let advance = |sorted: &[i64], mut at: usize, key: i64| {
        while sorted.get(at).is_some_and(|&v| v <= key) {
            at += 1;
        }
        at
    };
    let delta = |b: usize, h: usize| b as i64 - (h as i64).saturating_mul(multiplier);

    let mut b = advance(baseline, 1, first);
    let mut h = advance(highlight, 0, first);
    let (mut min, mut max) = (delta(b, h), delta(b, h));
    let (mut at_min, mut at_max) = ((b, h), (b, h));
    // the keys of the baseline first, then those of the highlight: the first of equal extremes wins
    let rest = baseline.get(1..).unwrap_or_default();
    for (keys, restart) in [(rest, false), (highlight, true)] {
        if restart {
            (b, h) = (0, 0);
        }
        for &key in keys {
            b = advance(baseline, b, key);
            h = advance(highlight, h, key);
            let d = delta(b, h);
            if d < min {
                (min, at_min) = (d, (b, h));
            } else if d > max {
                (max, at_max) = (d, (b, h));
            }
        }
    }

    let (n1, n2) = (baseline.len() as f64, highlight.len() as f64);
    let distance = |(b, h): (usize, usize)| b as f64 / n1 - h as f64 / n2;
    let low = (-distance(at_min)).clamp(0.0, 1.0);
    let high = distance(at_max);
    let d = if low >= high { low } else { high };

    let n = (n1 * n2 / (n1 + n2)).round();
    if n < 1.0 || !d.is_finite() {
        return None;
    }
    let probability = ksdist::complement(n as usize, d);
    probability.is_finite().then(|| probability.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(baseline: &[i64], highlight: &[i64], shifts: u32) -> f64 {
        let (mut b, mut h) = (baseline.to_vec(), highlight.to_vec());
        b.sort_unstable();
        h.sort_unstable();
        sorted_probability(&b, &h, shifts).unwrap()
    }

    // The known answers of C's mc_unittest(), which scipy made.
    #[test]
    fn probabilities_are_those_of_scipy() {
        let base = [
            1111, -2222, 33, 100, 100, 15555, -1, 19999, 888, 755, -1, -730,
        ];
        let cases = [
            (run(&[1, 2, 3], &[3, 4, 6], 0), "0.222222"),
            (run(&[1, 2, 3, 10, 10, 15], &[3, 4, 6], 1), "0.500000"),
            (
                run(
                    &[1, 2, 3, 10, 10, 15, 111, 19999, 8, 55, -1, -73],
                    &[3, 4, 6],
                    2,
                ),
                "0.347222",
            ),
            (run(&base, &[365, -123, 0], 2), "0.777778"),
        ];
        for (ours, c) in cases {
            assert_eq!(format!("{ours:.6}"), c);
        }
    }

    #[test]
    fn one_row_is_too_few_for_an_answer() {
        let mut samples = Samples::default();
        let one = || [1.0].into_iter();
        assert_eq!(samples.probability(one(), [1.0, 2.0].into_iter(), 0), None);
        assert_eq!(samples.probability([1.0, 2.0].into_iter(), one(), 0), None);
    }
}
