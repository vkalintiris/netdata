// SPDX-License-Identifier: GPL-3.0-or-later
//! Instances that are one to the user, added up: the processes of one program, the workers of one pool.
//!
//! Each instance wraps and starts again by itself, and instances come and go. A sum of running counts would jump then,
//! so what grows is added up from the increase of each instance: the total only grows, and a dimension takes its rate.

use nd_collect_framework::perf::{Object, Row};

use crate::Value;

/// One counter of all instances.
#[derive(Clone, Default)]
struct Column {
    /// Of the numbers now; None when an instance has none.
    sum: Option<u64>,
    largest: u64,
    base: u64,
    /// All that the instances grew since the group is known.
    grown: u64,
    /// How much the numbers and their bases grew at this read.
    step: Option<(u64, u64)>,
}

/// The counters of one object for one group of instances: the `S` of its chart table.
pub(super) struct Sum {
    object: &'static Object,
    columns: Vec<Column>,
}

impl Sum {
    pub fn new(object: &'static Object) -> Self {
        Self {
            object,
            columns: vec![Column::default(); object.counters.len()],
        }
    }

    /// Takes the instances of this read. With `hold` nothing is added to the totals, because it is not known which
    /// instance is which.
    pub fn add(&mut self, instances: &[&Row], hold: bool) {
        for (counter, column) in self.object.counters.iter().zip(&mut self.columns) {
            let samples = instances.iter().map(|row| row.sample(counter));
            let now: Option<Vec<_>> = samples.collect();
            let now = now.filter(|samples| !samples.is_empty());
            column.sum = now.as_ref().map(|s| s.iter().map(|s| s.value).sum());
            let largest = now.iter().flatten().map(|s| s.value).max();
            column.largest = largest.unwrap_or_default();
            let bases = now.iter().flatten().filter_map(|s| s.base);
            column.base = bases.sum();

            let steps = instances.iter().filter_map(|row| {
                let (now, before) = (row.sample(counter)?, row.before(counter)?);
                let base = now.base.unwrap_or(0).checked_sub(before.base.unwrap_or(0));
                Some((now.increase(&before)?, base?))
            });
            column.step = steps
                .reduce(|(a, b), (c, d)| (a.saturating_add(c), b.saturating_add(d)))
                .filter(|_| !hold && column.sum.is_some());
            let grew = column.step.map_or(0, |(value, _)| value);
            column.grown = column.grown.wrapping_add(grew);
        }
    }

    fn column(&self, counter: &str) -> Option<&Column> {
        let at = self.object.counters.iter().position(|c| *c == counter);
        // a mistake in the module, which its tests meet
        debug_assert!(at.is_some(), "{} has no {counter}", self.object.name);
        self.columns.get(at?).filter(|column| column.sum.is_some())
    }

    /// The numbers of all instances together.
    pub fn sum(&self, counter: &str) -> Value {
        Value::or_gap(self.column(counter).and_then(|c| c.sum))
    }
    /// The largest of them, as for a limit that each instance has.
    pub fn largest(&self, counter: &str) -> Value {
        Value::or_gap(self.column(counter).map(|c| c.largest))
    }
    /// For a counter that only grows, shown as a rate.
    pub fn grown(&self, counter: &str) -> Value {
        Value::or_gap(self.column(counter).map(|c| c.grown))
    }
    /// A share in percent of the numbers to their bases, `scale` times larger.
    pub fn fraction(&self, counter: &str, scale: f64) -> Value {
        let column = self.column(counter);
        percent(column.and_then(|c| c.sum.map(|sum| (sum, c.base))), scale)
    }
    /// The same of what both grew since the read before.
    pub fn fraction_of_growth(&self, counter: &str, scale: f64) -> Value {
        percent(self.column(counter).and_then(|c| c.step), scale)
    }
}

fn percent(of: Option<(u64, u64)>, scale: f64) -> Value {
    match of {
        Some((part, whole)) if whole > 0 => {
            Value::scaled(100.0 * part as f64 / whole as f64, scale)
        }
        _ => Value::Gap,
    }
}
