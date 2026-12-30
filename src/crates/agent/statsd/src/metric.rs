// SPDX-License-Identifier: GPL-3.0-or-later
//! What each type of metric keeps, and what a sample and a flush do to it.

use std::{collections::HashSet, sync::Arc};

use indexmap::IndexMap;
use nd_base::Seconds;
use nd_text::number::{str2ll, str2ndd};

use crate::chart::ChartDef;

/// Each type has its own namespace. The order is the order of the flush.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Gauge,
    Counter,
    Meter,
    Timer,
    Histogram,
    Set,
    Dictionary,
}

pub const KINDS: [Kind; 7] = [
    Kind::Gauge,
    Kind::Counter,
    Kind::Meter,
    Kind::Timer,
    Kind::Histogram,
    Kind::Set,
    Kind::Dictionary,
];

impl Kind {
    /// The type field of a line. A line without one is a meter.
    pub fn from_field(field: &[u8]) -> Option<Self> {
        Some(match field {
            b"g" => Self::Gauge,
            b"c" | b"C" => Self::Counter,
            b"" | b"m" => Self::Meter,
            b"ms" => Self::Timer,
            b"h" => Self::Histogram,
            b"s" => Self::Set,
            b"d" => Self::Dictionary,
            _ => return None,
        })
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Gauge => "gauge",
            Self::Counter => "counter",
            Self::Meter => "meter",
            Self::Timer => "timer",
            Self::Histogram => "histogram",
            Self::Set => "set",
            Self::Dictionary => "dictionary",
        }
    }
}

pub enum Data {
    Gauge(f64),
    /// Counters and meters: the total since the start.
    Counter(i64),
    /// Timers and histograms: the values of this interval.
    Series(Vec<f64>),
    Set(HashSet<Box<[u8]>>),
    /// The count of each value since the start.
    Dictionary(IndexMap<Box<[u8]>, i64>),
}

/// The statistics of the last flush of a timer or histogram, times the decimal detail.
#[derive(Clone, Copy, Debug, Default)]
pub struct Summary {
    pub min: i64,
    pub max: i64,
    pub percentile: i64,
    pub median: i64,
    pub stddev: i64,
    pub sum: i64,
}

/// How a metric decides about its private chart and its collection; filled at its first flush.
#[derive(Clone, Copy, Debug, Default)]
pub struct Plan {
    pub checked: bool,
    /// It has a private chart or feeds an application chart. Samples of other metrics are dropped.
    pub useful: bool,
    pub private: bool,
    pub gaps: bool,
    pub linked: bool,
    pub obsolete: bool,
}

/// The private chart of a metric.
pub struct Private {
    pub chart: Arc<ChartDef>,
    /// The values of a dictionary that have a dimension, in the order of the dimensions; `None` is `events`.
    pub keys: Vec<Option<usize>>,
    /// How many values of a dictionary were looked at.
    pub seen: usize,
}

pub struct Metric {
    pub name: Box<[u8]>,
    pub kind: Kind,
    pub data: Data,
    /// Samples since the start.
    pub events: i64,
    /// Samples since the last flush.
    pub count: u64,
    pub last_collected: Seconds,
    /// The value of the last flush; the average of a timer or histogram.
    pub last: i64,
    pub summary: Summary,
    pub plan: Plan,
    pub units: Option<Box<[u8]>>,
    pub dimension_name: Option<Box<[u8]>>,
    pub family: Option<Box<[u8]>>,
    /// A tag changed what the private chart is.
    pub retagged: bool,
    pub private_chart: Option<Private>,
}

/// `strtod` of the daemon, with the default of an absent value. What follows the number is ignored.
fn number(text: &[u8], default: f64) -> f64 {
    if text.is_empty() {
        default
    } else {
        str2ndd(text).0
    }
}

fn sampling_rate(text: &[u8], lowest: f64) -> f64 {
    let rate = number(text, 1.0);
    if rate < lowest { lowest } else { rate.min(1.0) }
}

impl Metric {
    pub fn new(name: &[u8], kind: Kind) -> Self {
        Self {
            name: name.into(),
            kind,
            data: match kind {
                Kind::Gauge => Data::Gauge(0.0),
                Kind::Counter | Kind::Meter => Data::Counter(0),
                Kind::Timer | Kind::Histogram => Data::Series(Vec::new()),
                Kind::Set => Data::Set(HashSet::new()),
                Kind::Dictionary => Data::Dictionary(IndexMap::new()),
            },
            events: 0,
            count: 0,
            last_collected: 0,
            last: 0,
            summary: Summary::default(),
            plan: Plan::default(),
            units: None,
            dimension_name: None,
            family: None,
            retagged: false,
            private_chart: None,
        }
    }

    /// One value. `zinit` only makes the metric known.
    pub fn sample(&mut self, value: &[u8], sampling: &[u8], max_unique: usize, now: Seconds) {
        if self.plan.checked && !self.plan.useful {
            return;
        }
        // counters and meters have a default value, the others need one
        if value.is_empty() && !matches!(self.data, Data::Counter(_)) {
            tracing::debug!(
                "STATSD: {} without a value is ignored",
                String::from_utf8_lossy(&self.name)
            );
            return;
        }
        if value == b"zinit" {
            return;
        }
        match &mut self.data {
            Data::Gauge(gauge) => {
                if matches!(value.first(), Some(b'+' | b'-')) {
                    *gauge += number(value, 1.0) / sampling_rate(sampling, 0.001);
                } else {
                    *gauge = number(value, 1.0);
                }
            }
            Data::Counter(total) => {
                let value = if value.is_empty() { 1 } else { str2ll(value).0 };
                let scaled = value as f64 / sampling_rate(sampling, 0.001);
                *total = total.wrapping_add(scaled.round_ties_even() as i64);
            }
            Data::Series(series) => {
                let times = (1.0 / sampling_rate(sampling, 0.01)).round_ties_even() as usize;
                series.extend(std::iter::repeat_n(number(value, 1.0), times));
            }
            Data::Set(set) => {
                if !set.contains(value) {
                    set.insert(value.into());
                }
            }
            Data::Dictionary(counts) => {
                let key: &[u8] = if !counts.contains_key(value) && counts.len() >= max_unique {
                    b"other"
                } else {
                    value
                };
                match counts.get_mut(key) {
                    Some(count) => *count += 1,
                    None => {
                        counts.insert(key.into(), 1);
                    }
                }
            }
        }
        self.events += 1;
        self.count += 1;
        self.last_collected = now;
        self.plan.obsolete = false;
    }

    /// The tags that shape the private chart.
    pub fn tag(&mut self, key: &[u8], value: &[u8]) {
        let field = match key {
            b"units" => &mut self.units,
            b"name" => &mut self.dimension_name,
            b"family" => &mut self.family,
            _ => return,
        };
        if field.as_deref() != Some(value) {
            *field = Some(value.into());
            self.retagged = true;
        }
    }

    /// Ends an interval. True when the metric was sampled in it.
    pub fn close_interval(&mut self, detail: i64, percentile: f64) -> bool {
        let updated = std::mem::take(&mut self.count) > 0;
        let scaled = |v: f64| (v * detail as f64).round() as i64;
        match &mut self.data {
            Data::Gauge(gauge) => {
                if updated {
                    self.last = (*gauge * detail as f64) as i64;
                }
            }
            Data::Counter(total) => {
                if updated {
                    self.last = *total;
                }
            }
            Data::Series(series) => {
                if updated {
                    series.sort_by(order);
                    let (average, stddev, sum) = moments(series);
                    self.last = scaled(average);
                    self.summary = Summary {
                        min: series.first().map_or(0, |&v| scaled(v)),
                        max: series.last().map_or(0, |&v| scaled(v)),
                        percentile: scaled(percentile_of(series, percentile / 100.0)),
                        median: scaled(percentile_of(series, 0.5)),
                        stddev: scaled(stddev),
                        sum: scaled(sum),
                    };
                    series.clear();
                } else {
                    self.last = 0;
                    self.summary = Summary::default();
                }
            }
            Data::Set(set) => {
                self.last = if updated { set.len() as i64 } else { 0 };
                set.clear();
            }
            Data::Dictionary(counts) => {
                self.last = if updated { counts.len() as i64 } else { 0 };
            }
        }
        updated
    }
}

/// The order of `sort_series()`: NaN first, infinities last.
fn order(a: &f64, b: &f64) -> std::cmp::Ordering {
    let class = |v: f64| {
        if v.is_nan() {
            0
        } else if v.is_infinite() {
            2
        } else {
            1
        }
    };
    class(*a)
        .cmp(&class(*b))
        .then_with(|| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
}

/// The average, population standard deviation and sum of the finite values.
fn moments(series: &[f64]) -> (f64, f64, f64) {
    let finite = || series.iter().copied().filter(|v| v.is_finite());
    let count = finite().count() as f64;
    let sum: f64 = finite().sum();
    if count == 0.0 {
        return (f64::NAN, f64::NAN, f64::NAN);
    }
    let average = sum / count;
    let variance = finite().map(|v| (v - average).powi(2)).sum::<f64>() / count;
    (average, variance.sqrt(), sum)
}

/// `percentile_on_sorted_series()`: linear interpolation between the two nearest values.
fn percentile_of(sorted: &[f64], fraction: f64) -> f64 {
    let index = fraction.clamp(0.0, 1.0) * sorted.len().saturating_sub(1) as f64;
    let low = sorted
        .get(index.floor() as usize)
        .copied()
        .unwrap_or(f64::NAN);
    let high = sorted.get(index.ceil() as usize).copied().unwrap_or(low);
    let weight = index - index.floor();
    if weight == 0.0 {
        low
    } else {
        low + weight * (high - low)
    }
}

#[cfg(test)]
mod tests {
    use super::moments;

    #[test]
    fn samples_that_are_no_numbers_are_left_out() {
        for series in [&[250.0][..], &[f64::NAN, 250.0, f64::INFINITY]] {
            assert_eq!(moments(series), (250.0, 0.0, 250.0), "{series:?}");
        }
        let (average, deviation, sum) = moments(&[f64::NAN, f64::NEG_INFINITY]);
        assert!(average.is_nan() && deviation.is_nan() && sum.is_nan());
    }
}
