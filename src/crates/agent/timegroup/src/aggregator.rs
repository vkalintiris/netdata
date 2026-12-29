// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of each method. C: one header per method under `web/api/queries`.

use crate::condition::Matcher;
use crate::number::str2ndd;
use crate::series::Reduction;
use crate::{Condition, Point, TimeGrouping};

/// The widest windows of `ses` and `des`, in points: `[web] ses max tg_des_window` and
/// `[web] des max tg_des_window`. A value of 1 or less means the default, 15, see [`Smoothing::normalized`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Smoothing {
    pub ses_max_window: i64,
    pub des_max_window: i64,
}

impl Default for Smoothing {
    fn default() -> Self {
        Self {
            ses_max_window: DEFAULT_MAX_WINDOW,
            des_max_window: DEFAULT_MAX_WINDOW,
        }
    }
}

const DEFAULT_MAX_WINDOW: i64 = 15;

fn effective_window(configured: i64) -> i64 {
    if configured <= 1 {
        DEFAULT_MAX_WINDOW
    } else {
        configured
    }
}

impl Smoothing {
    /// The windows actually used. C writes a replaced value back to the configuration, so whoever loads it has
    /// to do the same where this differs from what was read.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            ses_max_window: effective_window(self.ses_max_window),
            des_max_window: effective_window(self.des_max_window),
        }
    }
}

/// What a method needs to know about the rows of the query.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    /// Rows of the result.
    pub points: usize,
    /// Database points per row.
    pub group: usize,
    /// Other than 1 when the request asked for time resampling. `average` then divides by `resampling_divisor`
    /// instead of the number of values.
    pub resampling_group: usize,
    pub resampling_divisor: f64,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            points: 1,
            group: 1,
            resampling_group: 1,
            resampling_divisor: 1.0,
        }
    }
}

/// The smoothing factor `2 / (N + 1)` of exponential moving averages.
fn alpha(window: &Window, max_window: i64) -> f64 {
    let max_window = effective_window(max_window) as f64;
    // one database point per row gives a running average over the rows, else one per row
    let points = if window.group == 1 {
        window.points
    } else {
        window.group
    } as f64;
    let points = if points > max_window {
        max_window
    } else {
        points
    };
    2.0 / (points + 1.0)
}

/// The percentage in the options, if any, else the method's own. It is limited to `0..=max`.
fn percentage(options: &[u8], default: f64, max: f64) -> f64 {
    let options = options.split(|&c| c == 0).next().unwrap_or_default();
    if options.is_empty() {
        return default;
    }
    let mut percent = str2ndd(options).0;
    if !percent.is_finite() {
        percent = 0.0;
    }
    percent = percent.clamp(0.0, max);
    percent
}

#[derive(Clone, Copy, Debug, Default)]
struct Moments {
    count: u64,
    mean: f64,
    squares: f64,
}

impl Moments {
    /// Welford's running variance.
    fn add(&mut self, value: f64) {
        self.count += 1;
        if self.count == 1 {
            self.mean = value;
            self.squares = 0.0;
        } else {
            let mean = self.mean + (value - self.mean) / self.count as f64;
            self.squares += (value - self.mean) * (value - mean);
            self.mean = mean;
        }
    }

    fn deviation(&self) -> f64 {
        (self.squares / (self.count - 1) as f64).sqrt()
    }
}

#[derive(Clone, Copy, Debug)]
struct Signs {
    lowest_negative: Option<f64>,
    highest_positive: Option<f64>,
    zeros: bool,
}

impl Signs {
    const NONE: Self = Self {
        lowest_negative: None,
        highest_positive: None,
        zeros: false,
    };
}

/// What a condition method counts in the current row.
#[derive(Clone, Copy, Debug)]
enum Tally {
    Samples {
        matched: usize,
        count: usize,
    },
    Time {
        matched: f64,
        total: f64,
    },
    Flaps {
        flaps: usize,
        count: usize,
        /// Whether the condition held last, across rows.
        state: Option<bool>,
    },
    Times {
        times: usize,
        count: usize,
    },
}

#[derive(Clone, Debug)]
enum State {
    Average {
        sum: f64,
        count: usize,
        divisor: Option<f64>,
    },
    Sum {
        sum: f64,
        count: usize,
    },
    /// The value closest to zero.
    Min(Option<f64>),
    /// The value farthest from zero.
    Max(Option<f64>),
    Latest(Option<f64>),
    Extremes(Signs),
    IncrementalSum {
        first: f64,
        last: f64,
        count: usize,
    },
    Series {
        values: Vec<f64>,
        reduction: Reduction,
    },
    Stddev {
        moments: Moments,
        relative: bool,
    },
    Ses {
        alpha: f64,
        level: f64,
        count: usize,
    },
    Des {
        alpha: f64,
        beta: f64,
        level: f64,
        trend: f64,
        count: usize,
    },
    Condition {
        matcher: Matcher,
        tally: Tally,
    },
}

impl State {
    fn add(&mut self, value: f64) {
        match self {
            Self::Average { sum, count, .. } | Self::Sum { sum, count } => {
                *sum += value;
                *count += 1;
            }
            Self::Min(min) => {
                if min.is_none_or(|min| value.abs() < min.abs()) {
                    *min = Some(value);
                }
            }
            Self::Max(max) => {
                if max.is_none_or(|max| value.abs() > max.abs()) {
                    *max = Some(value);
                }
            }
            Self::Latest(latest) => *latest = Some(value),
            Self::Extremes(signs) => {
                if value > 0.0 {
                    if signs.highest_positive.is_none_or(|max| value > max) {
                        signs.highest_positive = Some(value);
                    }
                } else if value < 0.0 {
                    if signs.lowest_negative.is_none_or(|min| value < min) {
                        signs.lowest_negative = Some(value);
                    }
                } else {
                    signs.zeros = true;
                }
            }
            Self::IncrementalSum { first, last, count } => {
                if *count == 0 && first.is_nan() {
                    *first = value;
                } else {
                    *last = value;
                }
                *count += 1;
            }
            Self::Series { values, .. } => values.push(value),
            Self::Stddev { moments, .. } => moments.add(value),
            Self::Ses {
                alpha,
                level,
                count,
            } => {
                if *count == 0 {
                    *level = value;
                }
                *level = *alpha * value + (1.0 - *alpha) * *level;
                *count += 1;
            }
            Self::Des {
                alpha,
                beta,
                level,
                trend,
                count,
            } => {
                if *count > 0 {
                    if *count == 1 {
                        *trend = value - *trend;
                        *level = value;
                    }
                    let last_level = *level;
                    *level = *alpha * value + (1.0 - *alpha) * (*level + *trend);
                    *trend = *beta * (*level - last_level) + (1.0 - *beta) * *trend;
                } else {
                    *level = value;
                    *trend = value;
                }
                *count += 1;
            }
            Self::Condition { .. } => self.add_point(&Point::sample(value)),
        }
    }

    fn add_point(&mut self, point: &Point) {
        let Self::Condition { matcher, tally } = self else {
            if !point.is_gap {
                self.add(point.value);
            }
            return;
        };

        match tally {
            // Every delivery is a sample here, repeats of a wide point included, and the previous value is that of
            // the delivery before.
            Tally::Samples { matched, count } => {
                if matcher.eval(point.value, point.is_gap) {
                    *matched += point.samples;
                }
                *count += point.samples;
            }
            Tally::Time { matched, total } => {
                // judged even with no time, so that the condition sees every point
                let share = matcher.share(point);
                if point.duration > 0 {
                    *matched += share * point.duration as f64;
                    *total += point.duration as f64;
                }
            }
            Tally::Flaps {
                flaps,
                count,
                state,
            } => {
                let share = matcher.share(point);
                *count += point.samples;
                if !point.first {
                    return;
                }
                if point.count > 1 && share > 0.0 && share < 1.0 {
                    // true and false inside one window: at least one change
                    *flaps += 1;
                    *state = Some(true);
                } else {
                    let now = share > 0.0;
                    if *state == Some(false) && now {
                        *flaps += 1;
                    }
                    *state = Some(now);
                }
            }
            Tally::Times { times, count } => {
                let share = matcher.share(point);
                *count += point.samples;
                if point.first && share > 0.0 {
                    // a window keeps no order, so it counts once; a gap counts every slot
                    *times += if point.count > 1 { 1 } else { point.samples };
                }
            }
        }
    }

    fn flush(&mut self) -> Option<f64> {
        match self {
            Self::Average {
                sum,
                count,
                divisor,
            } => {
                let (sum, count) = (std::mem::take(sum), std::mem::take(count));
                (count > 0).then(|| sum / divisor.unwrap_or(count as f64))
            }
            Self::Sum { sum, count } => {
                let (sum, count) = (std::mem::take(sum), std::mem::take(count));
                (count > 0).then_some(sum)
            }
            Self::Min(value) | Self::Max(value) | Self::Latest(value) => value.take(),
            Self::Extremes(signs) => {
                let signs = std::mem::replace(signs, Signs::NONE);
                match (signs.highest_positive, signs.lowest_negative) {
                    (Some(max), Some(min)) => Some(if max.abs() > min.abs() { max } else { min }),
                    (Some(value), None) | (None, Some(value)) => Some(value),
                    (None, None) => signs.zeros.then_some(0.0),
                }
            }
            Self::IncrementalSum { first, last, count } => {
                let complete = *count > 0 && !first.is_nan() && !last.is_nan();
                let value = complete.then_some(*last - *first);
                if complete {
                    *first = *last;
                }
                *last = f64::NAN;
                *count = 0;
                value
            }
            Self::Series { values, reduction } => {
                if values.is_empty() {
                    return None;
                }
                let value = reduction.reduce(values);
                values.clear();
                value.is_finite().then_some(value)
            }
            Self::Stddev { moments, relative } => {
                let moments = std::mem::take(moments);
                match moments.count {
                    0 => None,
                    1 => Some(0.0),
                    _ => {
                        let value = if *relative {
                            let mean = moments.mean;
                            let magnitude = if mean < 0.0 { -mean } else { mean };
                            100.0 * moments.deviation() / magnitude
                        } else {
                            moments.deviation()
                        };
                        value.is_finite().then_some(value)
                    }
                }
            }
            // the smoothing runs across rows
            Self::Ses { level, count, .. } | Self::Des { level, count, .. } => {
                (*count > 0 && level.is_finite()).then_some(*level)
            }
            Self::Condition { tally, .. } => match tally {
                Tally::Samples { matched, count } => {
                    let (matched, count) = (std::mem::take(matched), std::mem::take(count));
                    (count > 0).then(|| matched as f64 * 100.0 / count as f64)
                }
                Tally::Time { matched, total } => {
                    let (matched, total) = (std::mem::take(matched), std::mem::take(total));
                    (total > 0.0).then(|| matched * 100.0 / total)
                }
                Tally::Flaps {
                    flaps: n, count, ..
                }
                | Tally::Times { times: n, count } => {
                    let (n, count) = (std::mem::take(n), std::mem::take(count));
                    (count > 0).then_some(n as f64)
                }
            },
        }
    }

    fn reset(&mut self) {
        match self {
            Self::Average { sum, count, .. } | Self::Sum { sum, count } => {
                *sum = 0.0;
                *count = 0;
            }
            Self::Min(value) | Self::Max(value) | Self::Latest(value) => *value = None,
            Self::Extremes(signs) => *signs = Signs::NONE,
            Self::IncrementalSum { first, last, count } => {
                *first = f64::NAN;
                *last = f64::NAN;
                *count = 0;
            }
            Self::Series { values, .. } => values.clear(),
            Self::Stddev { moments, .. } => *moments = Moments::default(),
            Self::Ses { level, count, .. } => {
                *level = 0.0;
                *count = 0;
            }
            Self::Des {
                level,
                trend,
                count,
                ..
            } => {
                *level = 0.0;
                *trend = 0.0;
                *count = 0;
            }
            Self::Condition { matcher, tally } => {
                matcher.reset();
                match tally {
                    Tally::Samples { matched, count } => (*matched, *count) = (0, 0),
                    Tally::Time { matched, total } => (*matched, *total) = (0.0, 0.0),
                    Tally::Flaps {
                        flaps,
                        count,
                        state,
                    } => (*flaps, *count, *state) = (0, 0, None),
                    Tally::Times { times, count } => (*times, *count) = (0, 0),
                }
            }
        }
    }
}

/// The running state of one [`TimeGrouping`] in one query.
#[derive(Clone, Debug)]
pub struct Aggregator {
    grouping: TimeGrouping,
    state: State,
}

impl Aggregator {
    /// `options` is the request's `time_group_options`, empty if absent: a percentage for `median`, `percentile`
    /// and the trimmed methods, a [`Condition`] for the condition methods, ignored by the rest. A malformed
    /// condition means `== 0`; reject it beforehand with [`TimeGrouping::check_options`].
    pub fn new(
        grouping: TimeGrouping,
        options: impl AsRef<[u8]>,
        window: &Window,
        smoothing: &Smoothing,
    ) -> Self {
        use TimeGrouping as G;
        let options = options.as_ref();

        // as many values as a row is expected to have, without trusting a huge group with the memory
        let series = |reduction| State::Series {
            values: Vec::with_capacity(window.group.clamp(10, 1024)),
            reduction,
        };
        let median = |default| {
            series(Reduction::Median(
                percentage(options, default, 50.0) / 100.0,
            ))
        };
        let percentile = |default| {
            series(Reduction::Percentile(
                percentage(options, default, 100.0) / 100.0,
            ))
        };
        let trimmed_mean = |default| {
            let trimmed = percentage(options, default, 50.0) / 100.0;
            series(Reduction::TrimmedMean(1.0 - trimmed * 2.0))
        };
        let condition = |tally| State::Condition {
            matcher: Matcher::new(Condition::parse(options).unwrap_or_default()),
            tally,
        };
        let stddev = |relative| State::Stddev {
            moments: Moments::default(),
            relative,
        };

        let state = match grouping {
            G::Average => State::Average {
                sum: 0.0,
                count: 0,
                divisor: (window.resampling_group != 1).then_some(window.resampling_divisor),
            },
            G::Sum => State::Sum { sum: 0.0, count: 0 },
            G::Min => State::Min(None),
            G::Max => State::Max(None),
            G::Latest => State::Latest(None),
            G::Extremes => State::Extremes(Signs::NONE),
            G::IncrementalSum => State::IncrementalSum {
                first: f64::NAN,
                last: f64::NAN,
                count: 0,
            },
            G::Median => median(0.0),
            G::TrimmedMedian1 => median(1.0),
            G::TrimmedMedian2 => median(2.0),
            G::TrimmedMedian3 => median(3.0),
            G::TrimmedMedian5 => median(5.0),
            G::TrimmedMedian10 => median(10.0),
            G::TrimmedMedian15 => median(15.0),
            G::TrimmedMedian20 => median(20.0),
            G::TrimmedMedian25 => median(25.0),
            G::TrimmedMean1 => trimmed_mean(1.0),
            G::TrimmedMean2 => trimmed_mean(2.0),
            G::TrimmedMean3 => trimmed_mean(3.0),
            G::TrimmedMean5 => trimmed_mean(5.0),
            G::TrimmedMean10 => trimmed_mean(10.0),
            G::TrimmedMean15 => trimmed_mean(15.0),
            G::TrimmedMean20 => trimmed_mean(20.0),
            G::TrimmedMean25 => trimmed_mean(25.0),
            G::Percentile25 => percentile(25.0),
            G::Percentile50 => percentile(50.0),
            G::Percentile75 => percentile(75.0),
            G::Percentile80 => percentile(80.0),
            G::Percentile90 => percentile(90.0),
            G::Percentile95 => percentile(95.0),
            G::Percentile97 => percentile(97.0),
            G::Percentile98 => percentile(98.0),
            G::Percentile99 => percentile(99.0),
            G::Stddev => stddev(false),
            G::Cv => stddev(true),
            G::Ses => State::Ses {
                alpha: alpha(window, smoothing.ses_max_window),
                level: 0.0,
                count: 0,
            },
            G::Des => {
                let alpha = alpha(window, smoothing.des_max_window);
                State::Des {
                    alpha,
                    beta: alpha,
                    level: 0.0,
                    trend: 0.0,
                    count: 0,
                }
            }
            G::PercentageOfSamples => condition(Tally::Samples {
                matched: 0,
                count: 0,
            }),
            G::PercentageOfTime => condition(Tally::Time {
                matched: 0.0,
                total: 0.0,
            }),
            G::NumberOfFlaps => condition(Tally::Flaps {
                flaps: 0,
                count: 0,
                state: None,
            }),
            G::NumberOfTimes => condition(Tally::Times { times: 0, count: 0 }),
        };

        Self { grouping, state }
    }

    pub fn grouping(&self) -> TimeGrouping {
        self.grouping
    }

    /// Whether the executor has to deliver missing data as gap points. `percentage-of-time` always does, as
    /// uncollected time belongs to its denominator; the other condition methods only if the condition names it.
    pub fn wants_gaps(&self) -> bool {
        match &self.state {
            State::Condition { matcher, tally } => {
                matches!(tally, Tally::Time { .. }) || matcher.condition.names_gap()
            }
            _ => false,
        }
    }

    /// Forgets everything about the previous metric.
    pub fn reset(&mut self) {
        self.state.reset();
    }

    /// Adds a collected value. Condition methods take it as [`Point::sample`].
    #[inline]
    pub fn add(&mut self, value: f64) {
        self.state.add(value);
    }

    /// Adds a delivery with all that is known about it. Methods without a condition take the value and skip gaps.
    #[inline]
    pub fn add_point(&mut self, point: &Point) {
        self.state.add_point(point);
    }

    /// Ends the row. `None` is a row without an answer, which the result marks empty with the value 0.
    #[inline]
    pub fn flush(&mut self) -> Option<f64> {
        self.state.flush()
    }
}
