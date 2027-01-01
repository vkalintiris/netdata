// SPDX-License-Identifier: GPL-3.0-or-later
//! One object: its rows, and the sample of each before.

use nd_perfdata::{Error, Sample};

use super::Snapshot;
use crate::Value;

/// What a module wants of an object of performance counters. The names are the English ones of Windows.
pub struct Object {
    pub name: &'static str,
    pub counters: &'static [&'static str],
}

/// The values of one instance, or of an object without instances.
#[derive(Clone)]
pub struct Row {
    object: &'static Object,
    name: String,
    nth: usize,
    /// In the order of the counters of the object.
    now: Vec<Option<Sample>>,
    before: Option<Vec<Option<Sample>>>,
}

impl Row {
    /// The name of the instance; empty for an object without instances.
    pub fn name(&self) -> &str {
        &self.name
    }
    /// 0 for the first instance of this name, 1 for the second, and so on.
    pub fn nth(&self) -> usize {
        self.nth
    }
    /// The instance `_Total`, which Windows adds up by itself.
    pub fn is_total(&self) -> bool {
        self.name == "_Total"
    }
    /// It was not there at the read before.
    pub fn is_new(&self) -> bool {
        self.before.is_none()
    }

    fn at(&self, counter: &str) -> Option<usize> {
        let at = self
            .object
            .counters
            .iter()
            .position(|name| *name == counter);
        // a mistake in the module, which its tests meet
        debug_assert!(
            at.is_some(),
            "{} has no counter {counter}",
            self.object.name
        );
        at
    }

    /// The reading itself, with its base and its type.
    pub fn sample(&self, counter: &str) -> Option<Sample> {
        self.now.get(self.at(counter)?).copied().flatten()
    }
    /// The reading before, None for a new instance. For a module that adds up instances: each wraps and starts again by
    /// itself, so only their [increases](Sample::increase) can be added.
    pub fn before(&self, counter: &str) -> Option<Sample> {
        let before = self.before.as_ref()?;
        before.get(self.at(counter)?).copied().flatten()
    }
    /// The number as it is in the block.
    pub fn raw(&self, counter: &str) -> Value {
        Value::or_gap(self.sample(counter).map(|sample| sample.value))
    }
    /// The value by the type of the counter; see [`Sample::value`].
    pub fn value(&self, counter: &str) -> Option<f64> {
        let at = self.at(counter)?;
        let before = self.before.as_ref().and_then(|all| all.get(at)?.as_ref());
        self.now.get(at)?.as_ref()?.value(before)
    }
    /// [`Row::value`], `scale` times larger, for a dimension with that divisor.
    pub fn scaled(&self, counter: &str, scale: f64) -> Value {
        self.value(counter)
            .map_or(Value::Gap, |value| Value::scaled(value, scale))
    }
}

/// Reads one object again and again.
pub struct Reader {
    object: &'static Object,
    rows: Vec<Row>,
    /// What the log knows to be missing.
    is_absent: bool,
    lacking: Vec<bool>,
}

impl Reader {
    pub fn new(object: &'static Object) -> Self {
        Self {
            object,
            rows: Vec::new(),
            is_absent: false,
            lacking: vec![false; object.counters.len()],
        }
    }

    /// The rows now: one for each instance in the order of Windows, `_Total` too, or one for an object without
    /// instances. None when the machine does not have the object. After an error the last samples stay.
    pub fn read(&mut self, snapshot: &Snapshot<'_>) -> Result<Option<&[Row]>, Error> {
        let name = self.object.name;
        let found = match &snapshot.block {
            Some(block) => block.object(&snapshot.names, name)?,
            None => None,
        };
        let Some(object) = found else {
            if !std::mem::replace(&mut self.is_absent, true) {
                tracing::info!("there are no performance counters '{name}'");
            }
            // one that comes back starts again
            self.rows.clear();
            return Ok(None);
        };
        if std::mem::take(&mut self.is_absent) {
            tracing::info!("the performance counters '{name}' are there");
        }

        let columns: Vec<_> = self
            .object
            .counters
            .iter()
            .map(|counter| object.counter(&snapshot.names, counter))
            .collect();
        let known = self.object.counters.iter().zip(&columns);
        for ((counter, column), lacking) in known.zip(&mut self.lacking) {
            if column.is_none() != *lacking {
                *lacking = column.is_none();
                let is = if *lacking { "is not" } else { "is" };
                tracing::info!("the counter '{counter}' of '{name}' {is} there");
            }
        }

        let mut found = Vec::new();
        if object.has_instances() {
            for instance in object.instances() {
                let instance = instance?;
                found.push((instance.name.to_string(), instance.row));
            }
        } else if let Some(row) = object.row()? {
            found.push((String::new(), row));
        }

        let old = std::mem::take(&mut self.rows);
        for (name, values) in found {
            let nth = self.rows.iter().filter(|row| row.name == name).count();
            let is_it = |row: &&Row| row.name == name && row.nth == nth;
            // they come in the same order each time
            let same = old.get(self.rows.len()).filter(is_it);
            let before = same.or_else(|| old.iter().find(is_it));
            let sample = |column: &Option<_>| column.as_ref().and_then(|c| values.sample(c));
            self.rows.push(Row {
                object: self.object,
                before: before.map(|row| row.now.clone()),
                now: columns.iter().map(sample).collect(),
                name,
                nth,
            });
        }
        Ok(Some(&self.rows))
    }
}
