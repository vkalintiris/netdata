// SPDX-License-Identifier: GPL-3.0-or-later
//! The sensors that have been seen, and their last values.

use std::{collections::HashSet, time::Duration};

use indexmap::IndexMap;

use crate::{
    bmc::{Reading, State, TYPE_UNKNOWN, Value, reading_type, units},
    sensor::{UnitChart, classify, unit_chart},
};

#[derive(Debug)]
pub struct Sensor {
    record_id: i32,
    number: i32,
    pub name: String,
    pub kind: &'static str,
    pub component: &'static str,
    /// The chart of values that its unit calls for. None for a sensor without a unit that has one.
    pub unit: Option<&'static UnitChart>,
    reading_type: i32,
    /// Whether it gets a chart of values, and one of states.
    pub charts_value: bool,
    pub charts_state: bool,
    pub state: State,
    /// When the state was last read.
    pub state_at: Duration,
    /// The last value, and when it was read.
    pub value: Option<(Value, Duration)>,
}

impl Sensor {
    /// The integer that a value is charted as, and the divisor that undoes the factor.
    pub fn divisor(&self) -> i32 {
        if self.reading_type == reading_type::DOUBLE {
            1000
        } else {
            1
        }
    }

    pub fn scaled(&self, value: Value) -> i64 {
        // `as` of a float cuts the fraction and stays within the range
        (value.as_f64() * f64::from(self.divisor())) as i64
    }

    fn is(&self, reading: &Reading, name: &str) -> bool {
        self.record_id == reading.record_id && self.number == reading.number && self.name == name
    }
}

/// Sensors by key, in the order of their first read. The key is the end of the chart ids.
#[derive(Default)]
pub struct Inventory {
    ignore: HashSet<i32>,
    ignore_status: HashSet<i32>,
    sensors: IndexMap<String, Sensor>,
}

impl Inventory {
    pub fn new(ignore: HashSet<i32>, ignore_status: HashSet<i32>) -> Self {
        Self {
            ignore,
            ignore_status,
            sensors: IndexMap::new(),
        }
    }

    pub fn sensors(&self) -> &IndexMap<String, Sensor> {
        &self.sensors
    }

    /// Takes over what one read found. `at` is when it finished.
    ///
    /// A sensor that cannot be read has no reading type, and its key would differ from the one it has when it can. So it is
    /// still the same sensor: a known one takes the state, and one that was first seen unreadable is replaced by its
    /// readable self.
    pub fn update(&mut self, readings: Vec<Reading>, at: Duration) {
        for reading in readings {
            let nothing_known = reading.state == State::Unknown
                && reading.sensor_type == TYPE_UNKNOWN
                && reading.units == units::UNKNOWN
                && reading.reading_type == reading_type::UNKNOWN
                && reading.name.is_empty();
            if nothing_known {
                continue;
            }
            let name = if reading.name.is_empty() {
                "UNNAMED"
            } else {
                &reading.name
            };
            let key = format!(
                "i{}_n{}_t{}_u{}_{name}",
                reading.record_id, reading.number, reading.reading_type, reading.units
            );
            let unreadable = reading.reading_type == reading_type::UNKNOWN;
            let mut found = self.sensors.get_index_of(&key);
            if found.is_none() && unreadable {
                found = self.sensors.values().position(|s| s.is(&reading, name));
            }
            if let Some((_, sensor)) = found.and_then(|at| self.sensors.get_index_mut(at)) {
                sensor.state = reading.state;
                sensor.state_at = at;
                if let Some(value) = reading.value {
                    sensor.value = Some((value, at));
                }
                continue;
            }
            if !unreadable {
                self.sensors.retain(|_, s| {
                    !(s.reading_type == reading_type::UNKNOWN && s.is(&reading, name))
                });
            }
            let (kind, component) = classify(reading.sensor_type, name);
            let unit = unit_chart(reading.units);
            let numeric = matches!(
                reading.reading_type,
                reading_type::BOOL | reading_type::UNSIGNED | reading_type::DOUBLE
            );
            let sensor = Sensor {
                record_id: reading.record_id,
                number: reading.number,
                name: name.to_owned(),
                kind,
                component,
                unit,
                reading_type: reading.reading_type,
                charts_value: unit.is_some()
                    && numeric
                    && !self.ignore.contains(&reading.record_id),
                charts_state: !self.ignore_status.contains(&reading.record_id),
                state: reading.state,
                state_at: at,
                value: reading.value.map(|value| (value, at)),
            };
            self.sensors.insert(key, sensor);
        }
    }
}

#[cfg(test)]
mod tests;
