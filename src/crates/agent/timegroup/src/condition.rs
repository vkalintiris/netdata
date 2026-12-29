// SPDX-License-Identifier: GPL-3.0-or-later
//! The condition `[operator][operand]` and how delivered points are judged against it. C: `tg-expression.h`.

use std::fmt;

use nd_base::Seconds;

use crate::number::{is_space, skip_spaces, str2ndd};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Comparison {
    /// `=`, `==`, `:` or no operator.
    #[default]
    Equal,
    /// `!`, `!=`, `!:`, `<>`.
    NotEqual,
    /// `<`
    Less,
    /// `<=`, `<:`
    LessOrEqual,
    /// `>`
    Greater,
    /// `>=`, `>:`
    GreaterOrEqual,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Operand {
    /// A finite constant.
    Number(f64),
    /// `gap`, `nan`, `null`, `empty`: missing data. Only equality and inequality can match it.
    Gap,
    /// `previous`, `last`: the sample before.
    Previous,
}

/// A parsed condition. The default is `== 0`, which an absent or blank text means too.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Condition {
    pub comparison: Comparison,
    pub operand: Operand,
}

impl Default for Condition {
    fn default() -> Self {
        Self {
            comparison: Comparison::Equal,
            operand: Operand::Number(0.0),
        }
    }
}

/// The text is not a condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidCondition;

impl fmt::Display for InvalidCondition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Invalid time-group condition.")
    }
}

impl std::error::Error for InvalidCondition {}

impl Condition {
    /// Parses a condition. An operator alone compares with 0. The text ends at a NUL byte, as a C string does.
    pub fn parse(text: impl AsRef<[u8]>) -> Result<Self, InvalidCondition> {
        let text = text.as_ref();
        let text = text.split(|&c| c == 0).next().unwrap_or_default();

        let mut condition = Self::default();
        let text = skip_spaces(text);
        if text.is_empty() {
            return Ok(condition);
        }

        use Comparison::*;
        let (comparison, rest) = match text {
            [b'!', b'=' | b':', rest @ ..] | [b'!', rest @ ..] | [b'<', b'>', rest @ ..] => {
                (NotEqual, rest)
            }
            [b'>', b'=' | b':', rest @ ..] => (GreaterOrEqual, rest),
            [b'>', rest @ ..] => (Greater, rest),
            [b'<', b'=' | b':', rest @ ..] => (LessOrEqual, rest),
            [b'<', rest @ ..] => (Less, rest),
            [b'=', b'=', rest @ ..] | [b'=' | b':', rest @ ..] => (Equal, rest),
            _ => (Equal, text),
        };
        condition.comparison = comparison;

        let rest = skip_spaces(rest);
        match rest {
            [] => {}
            [c, ..] if c.is_ascii_alphabetic() => condition.operand = word(rest)?,
            _ => condition.operand = Operand::Number(number(rest)?),
        }
        Ok(condition)
    }

    /// Whether missing data has to be delivered for this condition to be answered.
    pub(crate) fn names_gap(&self) -> bool {
        self.operand == Operand::Gap
    }
}

/// A word operand, which nothing but spaces may follow.
fn word(text: &[u8]) -> Result<Operand, InvalidCondition> {
    let end = text.iter().position(|&c| is_space(c)).unwrap_or(text.len());
    let (word, tail) = text.split_at(end);
    let is = |token: &str| word.eq_ignore_ascii_case(token.as_bytes());

    let operand = if ["gap", "nan", "null", "empty"].into_iter().any(is) {
        Operand::Gap
    } else if ["previous", "last"].into_iter().any(is) {
        Operand::Previous
    } else {
        return Err(InvalidCondition);
    };

    if skip_spaces(tail).is_empty() {
        Ok(operand)
    } else {
        Err(InvalidCondition)
    }
}

fn number(text: &[u8]) -> Result<f64, InvalidCondition> {
    // it has to look like a number: str2ndd() reads anything else as zero
    let unsigned = match text {
        [b'-' | b'+', rest @ ..] => rest,
        _ => text,
    };
    if !matches!(unsigned, [b'0'..=b'9', ..] | [b'.', b'0'..=b'9', ..]) {
        return Err(InvalidCondition);
    }

    let (number, length) = str2ndd(text);
    if !number.is_finite() || !skip_spaces(&text[length..]).is_empty() {
        return Err(InvalidCondition);
    }
    Ok(number)
}

/// One delivery of a stored point to an output row, as the condition methods see it.
///
/// Above tier 0 a stored point is not a sample: it is min, max and sum over `count` collected samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// The value fetched for the row, interpolated when the point is delivered again.
    pub value: f64,
    /// The stored sum, never interpolated.
    pub sum: f64,
    pub min: f64,
    pub max: f64,
    /// Collected samples behind the point, 1 at tier 0. With the `anomaly-bit` option it must be 1, because
    /// `value` is then a rate while `min` and `max` are not.
    pub count: usize,
    /// Seconds of the current row that this delivery covers.
    pub duration: Seconds,
    /// Sample slots the delivery stands for. A gap counts every slot it covers.
    pub samples: usize,
    pub is_gap: bool,
    /// False when a point wider than a row was already delivered to an earlier one.
    pub first: bool,
}

impl Point {
    /// A single collected sample covering one second.
    pub fn sample(value: f64) -> Self {
        Self {
            value,
            sum: value,
            min: value,
            max: value,
            count: 1,
            duration: 1,
            samples: 1,
            is_gap: false,
            first: true,
        }
    }

    /// Missing data.
    pub fn gap(duration: Seconds, samples: usize, first: bool) -> Self {
        Self {
            value: f64::NAN,
            sum: f64::NAN,
            min: f64::NAN,
            max: f64::NAN,
            count: 0,
            duration,
            samples,
            is_gap: true,
            first,
        }
    }

    /// The average of the stored window, immune to the interpolation of `value`.
    fn average(&self) -> f64 {
        if self.count > 1 && self.sum.is_finite() {
            self.sum / self.count as f64
        } else {
            self.value
        }
    }

    /// Stands for more than one sample. Equal extremes still make it a window, not a sample.
    fn is_window(&self) -> bool {
        self.count > 1 && self.min.is_finite() && self.max.is_finite()
    }
}

fn compare(comparison: Comparison, value: f64, target: f64) -> bool {
    match comparison {
        Comparison::Equal => value == target,
        Comparison::NotEqual => value != target,
        Comparison::Less => value < target,
        Comparison::LessOrEqual => value <= target,
        Comparison::Greater => value > target,
        Comparison::GreaterOrEqual => value >= target,
    }
}

/// A condition with what it remembers of one metric. It survives the flush of a row.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Matcher {
    pub(crate) condition: Condition,
    /// The last collected value.
    previous: Option<f64>,
    /// The highest value of the previous stored window, for counting drops above tier 0.
    previous_max: f64,
    /// The share of the last first delivery, replayed for its repeats.
    delivered: Option<f64>,
}

impl Matcher {
    pub(crate) fn new(condition: Condition) -> Self {
        Self {
            condition,
            previous: None,
            previous_max: 0.0,
            delivered: None,
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.condition);
    }

    /// Judges one value and makes it the previous one. Gaps match only a gap condition and do not move the
    /// previous value, so a drop across a gap is still a drop.
    pub(crate) fn eval(&mut self, value: f64, is_gap: bool) -> bool {
        let comparison = self.condition.comparison;
        let matched = match self.condition.operand {
            Operand::Gap => match comparison {
                Comparison::Equal => is_gap,
                Comparison::NotEqual => !is_gap,
                _ => false,
            },
            _ if is_gap => false,
            // the first sample has nothing before it and never matches
            Operand::Previous => self
                .previous
                .is_some_and(|previous| compare(comparison, value, previous)),
            Operand::Number(target) => compare(comparison, value, target),
        };

        if !is_gap {
            self.previous = Some(value);
        }
        matched
    }

    /// [`Self::eval`] without remembering anything.
    fn peek(&self, point: &Point) -> f64 {
        let mut probe = *self;
        f64::from(probe.eval(point.value, point.is_gap))
    }

    /// The share of a stored window that matched, assuming the value was only ever `min` or `max`, mixed so that
    /// the mean is the recorded average.
    fn window_share(&self, point: &Point, target: f64) -> f64 {
        let comparison = self.condition.comparison;
        let (min, max) = (point.min, point.max);
        if max <= min {
            return f64::from(compare(comparison, point.average(), target));
        }

        let w = ((point.average() - min) / (max - min)).clamp(0.0, 1.0);

        let t = target;
        match comparison {
            Comparison::GreaterOrEqual if t <= min => 1.0,
            Comparison::GreaterOrEqual if t > max => 0.0,
            Comparison::GreaterOrEqual => w,
            Comparison::Greater if t < min => 1.0,
            Comparison::Greater if t >= max => 0.0,
            Comparison::Greater => w,
            Comparison::LessOrEqual if t >= max => 1.0,
            Comparison::LessOrEqual if t < min => 0.0,
            Comparison::LessOrEqual => 1.0 - w,
            Comparison::Less if t > max => 1.0,
            Comparison::Less if t <= min => 0.0,
            Comparison::Less => 1.0 - w,
            Comparison::Equal if t == min => 1.0 - w,
            Comparison::Equal if t == max => w,
            Comparison::Equal => 0.0,
            Comparison::NotEqual if t == min => w,
            Comparison::NotEqual if t == max => 1.0 - w,
            Comparison::NotEqual => 1.0,
        }
    }

    /// The share of a delivery that matched: 0 or 1 for a sample, an estimate for a stored window.
    pub(crate) fn share(&mut self, point: &Point) -> f64 {
        if !point.first {
            // A repeat moves nothing. Against the previous sample it cannot be judged again, because the previous
            // sample is now the point itself.
            return match self.condition.operand {
                Operand::Previous => self.delivered.unwrap_or_else(|| self.peek(point)),
                Operand::Number(target) if point.is_window() => self.window_share(point, target),
                _ => self.peek(point),
            };
        }

        let share = match self.condition.operand {
            Operand::Previous if point.count > 1 && self.previous.is_some() => {
                // Only a drop can be proven across windows: a minimum below the previous maximum.
                let mut dropped = false;
                let share = if self.condition.comparison == Comparison::Less {
                    dropped = point.min.is_finite() && point.min < self.previous_max;
                    f64::from(dropped)
                } else {
                    f64::from(self.eval(point.average(), point.is_gap))
                };
                self.previous = Some(point.average());

                // after a drop the counter restarted from the minimum, so that is what the next window must pass
                if dropped {
                    if point.min.is_finite() {
                        self.previous_max = point.min;
                    }
                } else if point.max.is_finite() {
                    self.previous_max = point.max;
                }
                share
            }
            Operand::Number(target) if point.is_window() => {
                let share = self.window_share(point, target);
                if !point.is_gap {
                    self.previous = Some(point.average());
                    if point.max.is_finite() {
                        self.previous_max = point.max;
                    }
                }
                share
            }
            operand => {
                let value = point.average();
                // a sample after a window is compared with the window's bound, not with its average
                if operand == Operand::Previous
                    && self.condition.comparison == Comparison::Less
                    && self.previous.is_some()
                    && !point.is_gap
                {
                    self.previous = Some(self.previous_max);
                }
                let share = f64::from(self.eval(value, point.is_gap));

                let bound = if point.count > 1 { point.max } else { value };
                if !point.is_gap && bound.is_finite() {
                    self.previous_max = bound;
                }
                share
            }
        };

        self.delivered = Some(share);
        share
    }
}
