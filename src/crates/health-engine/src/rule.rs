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

    /// What the database has: only the parts that are there.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (name, seconds) in [("up", self.up), ("down", self.down)] {
            if seconds != 0 {
                text += &format!("{name} {seconds}s ");
            }
        }
        if self.multiplier != 0.0 {
            text += &format!("multiplier {:.1} ", self.multiplier);
        }
        if self.max != 0 {
            text += &format!("max {}s", self.max);
        }
        text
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

impl Repeat {
    /// What the database has.
    pub fn text(&self) -> String {
        format!("warning {}s critical {}s", self.warning, self.critical)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_of_a_delay_is_that_of_c() {
        let text = |up, down, multiplier, max| {
            Delay {
                up,
                down,
                max,
                multiplier,
            }
            .text()
        };
        assert_eq!(text(0, 0, 0.0, 0), "");
        assert_eq!(text(5, 0, 1.0, 5), "up 5s multiplier 1.0 max 5s");
        assert_eq!(text(-5, 7, -0.04, 0), "up -5s down 7s multiplier -0.0 ");
        // halves go to the even digit, unless the number is not quite one
        let multipliers = [1.25, 1.35, 1.75, 123_456_789.0].map(|one| text(0, 0, one, 0));
        let expected = ["1.2", "1.4", "1.8", "123456792.0"].map(|one| format!("multiplier {one} "));
        assert_eq!(multipliers, expected);
    }
}
