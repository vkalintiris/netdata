// SPDX-License-Identifier: GPL-3.0-or-later
//! The definition of an alert, as an alert file gives it.

mod file;
mod json;
mod lookup;

pub use file::{Contents, read_file};
pub use lookup::{Comparison, DataSource, DimensionGroup, Lookup, Options, TimeGroup};

use crate::expression::Expression;

/// A text that is not given is empty.
#[derive(Debug, Clone, Default)]
pub struct Rule {
    pub name: Vec<u8>,
    /// Where the rule starts in its file.
    pub line: usize,
    /// A rule may be read and never used, for example because an expression does not parse.
    pub enabled: bool,
    /// `on` is the context of charts, not one chart.
    pub template: bool,
    pub on: Vec<u8>,
    pub host_labels: Vec<u8>,
    pub chart_labels: Vec<u8>,

    pub summary: Vec<u8>,
    pub info: Vec<u8>,
    pub kind: Vec<u8>,
    pub component: Vec<u8>,
    pub class: Vec<u8>,
    pub units: Vec<u8>,

    pub lookup: Lookup,
    pub calculation: Option<Expression>,
    pub warning: Option<Expression>,
    pub critical: Option<Expression>,
    /// Seconds between two evaluations.
    pub every: i32,

    pub no_clear_notification: bool,
    pub exec: Vec<u8>,
    pub recipient: Vec<u8>,
    pub delay: Delay,
    pub repeat: Repeat,
    /// The rule has a `repeat` line: a number that it leaves out is that of `netdata.conf`, also in its identity.
    pub custom_repeat: bool,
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

impl Rule {
    /// Why the rule cannot be used, if so.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.on.is_empty() {
            Err(if self.template {
                "missing match 'on' parameter for context"
            } else {
                "missing match 'on' parameter for instance"
            })
        } else if self.every <= 0 {
            Err("missing update frequency")
        } else if self.lookup.after == 0
            && self.calculation.is_none()
            && self.warning.is_none()
            && self.critical.is_none()
        {
            Err("no db lookup, calculation and warning/critical conditions")
        } else if !self.delay.multiplier.is_finite() {
            Err("non-finite delay multiplier")
        } else {
            Ok(())
        }
    }
}
