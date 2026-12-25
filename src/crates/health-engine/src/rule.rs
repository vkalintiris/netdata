// SPDX-License-Identifier: GPL-3.0-or-later
//! The rule of an alert, as the engine uses it.

use crate::expression::Expression;

/// A text that is not given is empty.
#[derive(Debug, Clone, Default)]
pub struct Rule {
    pub name: Vec<u8>,
    /// A rule may be read and never used, for example because an expression does not parse.
    pub enabled: bool,
    /// `on` is the context of charts, not one chart.
    pub template: bool,
    pub on: Vec<u8>,
    pub host_labels: Vec<u8>,
    pub chart_labels: Vec<u8>,

    pub summary: Vec<u8>,
    pub info: Vec<u8>,

    /// The database query covers this many seconds, relative to `before`. 0 means that there is no query.
    pub after: i32,
    pub before: i32,
    pub calculation: Option<Expression>,
    pub warning: Option<Expression>,
    pub critical: Option<Expression>,
    /// Seconds between two evaluations.
    pub every: i32,

    pub no_clear_notification: bool,
    pub delay: Delay,
    pub repeat: Repeat,
}

/// How long a notification waits, in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Delay {
    pub up: i32,
    pub down: i32,
    pub max: i32,
    pub multiplier: f32,
}

impl Default for Delay {
    fn default() -> Self {
        Self {
            up: 0,
            down: 0,
            max: 0,
            multiplier: 1.0,
        }
    }
}

impl Delay {
    /// A delay after one more change of the status.
    pub(crate) fn multiplied(&self, delay: i32) -> f32 {
        delay as f32 * self.multiplier
    }

    /// The same as a whole number, at most the longest one.
    pub(crate) fn after_change(&self, delay: i32) -> i32 {
        (self.multiplied(delay) as i32).min(self.max)
    }
}

/// Seconds between two notifications of an alert that stays raised, 0 for none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Repeat {
    pub warning: u32,
    pub critical: u32,
}
