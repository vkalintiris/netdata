// SPDX-License-Identifier: GPL-3.0-or-later
//! What the samples of one update mean, before they are spread over intervals.

use nd_base::Algorithm;

use crate::{Collected, DimensionCollection, DimensionInfo, Lane};

/// A counter that went back overflowed only when that makes it grow by less than this part of its range. Otherwise it was
/// reset.
const MAX_OVERFLOW: u64 = 10;

/// The description of a dimension during one update.
pub(super) struct Row {
    pub algorithm: Algorithm,
    multiplier: f64,
    divisor: f64,
    ignore_resets: bool,
    /// The counter was reset or overflowed in this update.
    pub reset: bool,
}

impl Row {
    pub fn new(info: &DimensionInfo) -> Self {
        Self {
            algorithm: info.algorithm,
            multiplier: f64::from(info.multiplier),
            divisor: f64::from(info.divisor),
            ignore_resets: info.ignore_resets,
            reset: false,
        }
    }
    fn scale(&self, value: f64) -> f64 {
        value * self.multiplier / self.divisor
    }
    pub fn is_counter(&self) -> bool {
        self.algorithm == Algorithm::Incremental
    }
}

/// Sums over the dimensions that were collected.
#[derive(Default)]
struct Totals {
    collected: f64,
    increase: f64,
}

/// Sets what each dimension adds in this update: a value or a percentage, and for counters the increase.
pub(super) fn calculate(dimensions: &mut [DimensionCollection], rows: &mut [Row]) {
    let mut totals = Totals::default();
    for (state, row) in dimensions.iter_mut().zip(rows.iter_mut()) {
        if !state.updated {
            continue;
        }
        if row.algorithm == Algorithm::PercentOfIncrementalRow && state.lane.went_back() {
            row.reset = !row.ignore_resets;
            state.lane.keep_collected();
        }
        totals.collected += state.lane.collected();
        if state.has_baseline() {
            totals.increase += state.lane.difference();
        }
    }

    let percent = |part: f64, total: f64| {
        if total == 0.0 {
            0.0
        } else {
            100.0 * part / total
        }
    };
    for (state, row) in dimensions.iter_mut().zip(rows.iter_mut()) {
        state.calculated = if !state.updated {
            0.0
        } else {
            match row.algorithm {
                Algorithm::Absolute => row.scale(state.lane.collected()),
                Algorithm::PercentOfAbsoluteRow => {
                    percent(state.lane.collected(), totals.collected)
                }
                _ if !state.has_baseline() => 0.0,
                Algorithm::PercentOfIncrementalRow => {
                    percent(state.lane.difference(), totals.increase)
                }
                Algorithm::Incremental => {
                    let (increase, went_back) = state.lane.counter_increase();
                    row.reset = went_back && !row.ignore_resets;
                    row.scale(increase)
                }
            }
        };
    }
}

impl DimensionCollection {
    /// The first sample has nothing to be compared with.
    pub(super) fn has_baseline(&self) -> bool {
        self.counter > 1
    }
}

impl Lane {
    /// Collection goes on from the same values.
    pub(crate) fn change_type(&mut self, float: bool) {
        *self = match *self {
            Self::Integer {
                collected,
                last,
                max,
            } if float => Self::Float {
                collected: collected as f64,
                last: last as f64,
                max: max as f64,
            },
            // the casts saturate
            Self::Float {
                collected,
                last,
                max,
            } if !float => Self::Integer {
                collected: collected as i64,
                last: last as i64,
                max: max as u64,
            },
            same => same,
        };
    }
    pub(super) fn set(&mut self, value: Collected) {
        match self {
            Self::Integer { collected, max, .. } => {
                *collected = match value {
                    Collected::Integer(value) => value,
                    // saturates
                    Collected::Float(value) => value as i64,
                };
                *max = (*max).max(collected.unsigned_abs());
            }
            Self::Float { collected, max, .. } => {
                *collected = as_float(value);
                *max = max.max(collected.abs());
            }
        }
    }
    /// The value of the last update, as a child tells it.
    pub(super) fn set_last(&mut self, value: Collected) {
        match self {
            Self::Integer { last, .. } => {
                *last = match value {
                    Collected::Integer(value) => value,
                    Collected::Float(value) => value as i64,
                }
            }
            Self::Float { last, .. } => *last = as_float(value),
        }
    }
    pub(super) fn keep_collected(&mut self) {
        match self {
            Self::Integer {
                collected, last, ..
            } => *last = *collected,
            Self::Float {
                collected, last, ..
            } => *last = *collected,
        }
    }
    pub(super) fn clear_collected(&mut self) {
        match self {
            Self::Integer { collected, .. } => *collected = 0,
            Self::Float { collected, .. } => *collected = 0.0,
        }
    }
    fn collected(&self) -> f64 {
        match self {
            Self::Integer { collected, .. } => *collected as f64,
            Self::Float { collected, .. } => *collected,
        }
    }
    fn went_back(&self) -> bool {
        match self {
            Self::Integer {
                collected, last, ..
            } => collected < last,
            Self::Float {
                collected, last, ..
            } => collected < last,
        }
    }
    fn difference(&self) -> f64 {
        match self {
            Self::Integer {
                collected, last, ..
            } => collected.wrapping_sub(*last) as f64,
            Self::Float {
                collected, last, ..
            } => collected - last,
        }
    }
    /// How much a counter grew, and whether it went back. Integers are 64-bit unsigned counters in signed clothes; one that
    /// never went above 32 bits is taken for a 32-bit counter.
    fn counter_increase(&self) -> (f64, bool) {
        match self {
            Self::Integer {
                collected,
                last,
                max,
            } => {
                let (new, old) = (collected.cast_unsigned(), last.cast_unsigned());
                if new >= old {
                    return ((new - old).cast_signed() as f64, false);
                }
                let greatest = u64::from(u32::MAX);
                let (range, growth) = if (*max).max(old) > greatest {
                    (u64::MAX, new.wrapping_sub(old))
                } else {
                    (greatest, greatest - old + new + 1)
                };
                let overflowed = growth < range / 100 * MAX_OVERFLOW;
                (if overflowed { growth as f64 } else { 0.0 }, true)
            }
            Self::Float {
                collected, last, ..
            } if collected < last => (0.0, true),
            Self::Float {
                collected, last, ..
            } => (collected - last, false),
        }
    }
}

fn as_float(value: Collected) -> f64 {
    match value {
        Collected::Integer(value) => value as f64,
        Collected::Float(value) => value,
    }
}
