// SPDX-License-Identifier: GPL-3.0-or-later
//! The definition of an alert in an alert file, and its identity.

mod conf;
mod duration;
mod file;
mod float;
mod json;
mod lookup;
mod payload;
mod value;
mod words;

pub use conf::write_file;
pub use file::{Item, read_file};
pub use json::{Origin, uuid, write_page};
pub use lookup::{Comparison, DataSource, DimensionGroup, Lookup, Options, TimeGroup};
pub use payload::{Need, Payload, Program, read_payload};
#[cfg(any(test, feature = "fixtures"))]
pub(crate) use words::alert_name;

use crate::rule::Rule;

/// A text that is not given is empty.
#[derive(Debug, Clone, Default)]
pub struct Definition {
    pub rule: Rule,
    /// Where it starts in its file.
    pub line: usize,
    pub kind: Vec<u8>,
    pub component: Vec<u8>,
    pub class: Vec<u8>,
    pub units: Vec<u8>,
    pub lookup: Lookup,
    pub exec: Vec<u8>,
    pub recipient: Vec<u8>,
    /// There is a `repeat` line: a number that it leaves out is that of `netdata.conf`, also in the identity.
    pub custom_repeat: bool,
}

impl Definition {
    /// Why the rule cannot be used, if so.
    pub fn validate(&self) -> Result<(), &'static str> {
        let rule = &self.rule;
        if rule.on.is_empty() {
            Err(if rule.template {
                "missing match 'on' parameter for context"
            } else {
                "missing match 'on' parameter for instance"
            })
        } else if rule.every <= 0 {
            Err("missing update frequency")
        } else if rule.after == 0
            && rule.calculation.is_none()
            && rule.warning.is_none()
            && rule.critical.is_none()
        {
            Err("no db lookup, calculation and warning/critical conditions")
        } else if !rule.delay.multiplier.is_finite() {
            Err("non-finite delay multiplier")
        } else {
            Ok(())
        }
    }
}
