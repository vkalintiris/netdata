// SPDX-License-Identifier: GPL-3.0-or-later

//! One reading of one counter, and the arithmetic on two of them.

use crate::block::Clocks;
use crate::counter_type::{CounterType, Formula};

/// A 32-bit counter that seems to step this far or farther went back.
const HALF_OF_32_BITS: u32 = 1 << 31;

/// Ticks in a second of the clock in units of 100 ns.
pub(crate) const TICKS_100NS: i64 = 10_000_000;

/// All that one reading of a counter needs for its value. Small and `Copy`: keep it until the next reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub kind: CounterType,
    /// The raw number, N.
    pub value: u64,
    /// The raw number of the base counter, B. `None` if the type needs none or the block lacks it.
    pub base: Option<u64>,
    /// Whether they are 8 bytes wide; numbers of 4 bytes wrap.
    pub(crate) wide: bool,
    pub(crate) wide_base: bool,
    /// The clock that the type goes with, T, and its ticks in a second, F.
    pub time: i64,
    pub frequency: i64,
}

/// The increase of a raw number that is 4 or 8 bytes wide; `None` if it went back.
fn increase(before: u64, now: u64, wide: bool) -> Option<u64> {
    if wide {
        return now.checked_sub(before);
    }
    // Truncation is the point: a 32-bit counter wraps.
    let step = (now as u32).wrapping_sub(before as u32);
    (step < HALF_OF_32_BITS).then_some(u64::from(step))
}

fn divide(dividend: f64, divisor: f64) -> Option<f64> {
    (divisor > 0.0).then(|| dividend / divisor)
}

impl Sample {
    /// How much N grew since `before`; `None` if it went back or `before` is of another type.
    pub fn increase(&self, before: &Sample) -> Option<u64> {
        if before.kind != self.kind {
            return None;
        }
        increase(before.value, self.value, self.wide)
    }

    fn base_increase(&self, before: &Sample) -> Option<u64> {
        increase(before.base?, self.base?, self.wide_base)
    }

    /// Ticks of the clock since `before`, if it advanced.
    fn elapsed_ticks(&self, before: &Sample) -> Option<f64> {
        let ticks = self.time.checked_sub(before.time)?;
        (ticks > 0).then_some(ticks as f64)
    }

    /// The same reading against the block's clock of 100 ns. Some providers (`APP_POOL_WAS`) give start times in
    /// wall-clock time under the type `ELAPSED_TIME`, which would go with the object's clock.
    pub fn on_wall_clock(mut self, clocks: Clocks) -> Sample {
        self.time = clocks.time_100ns;
        self.frequency = TICKS_100NS;
        self
    }

    /// The value as its type defines it; see [`Formula`] for each, and the head of the crate for when there is none.
    /// `before` is the previous reading of the same counter of the same instance; types that need one reading only
    /// ignore it. A percentage is not cut at 100: a process on two processors has 200. An inverse timer never goes
    /// below 0.
    pub fn value(&self, before: Option<&Sample>) -> Option<f64> {
        let formula = self.kind.formula()?;
        match formula {
            Formula::Raw => return Some(self.value as f64),
            Formula::RawFraction => return divide(100.0 * self.value as f64, self.base? as f64),
            Formula::Elapsed => {
                let since = u64::try_from(self.time).ok()?.checked_sub(self.value)?;
                // Zero means that the thing has not started.
                return (self.value != 0)
                    .then(|| divide(since as f64, self.frequency as f64))
                    .flatten();
            }
            _ => {}
        }

        let before = before?;
        let grew = self.increase(before)? as f64;
        match formula {
            Formula::Delta => Some(grew),
            Formula::Rate => divide(grew * self.frequency as f64, self.elapsed_ticks(before)?)
                .filter(|_| self.frequency > 0),
            Formula::QueueLength => divide(grew, self.elapsed_ticks(before)?),
            Formula::Percent => divide(100.0 * grew, self.elapsed_ticks(before)?),
            Formula::PrecisionPercent => divide(100.0 * grew, self.base_increase(before)? as f64),
            // The two clocks of a reading are not taken at one instant, so an idle share may exceed the whole.
            Formula::InversePercent => {
                let idle = divide(grew, self.elapsed_ticks(before)?)?;
                Some((100.0 * (1.0 - idle)).max(0.0))
            }
            Formula::SampleFraction => divide(100.0 * grew, self.base_increase(before)? as f64),
            Formula::AverageTime | Formula::AverageCount => {
                let operations = self.base_increase(before)?;
                if operations == 0 {
                    return (grew == 0.0).then_some(0.0);
                }
                let each = grew / operations as f64;
                if formula == Formula::AverageTime {
                    divide(each, self.frequency as f64)
                } else {
                    Some(each)
                }
            }
            Formula::Raw | Formula::RawFraction | Formula::Elapsed => None,
        }
    }
}
