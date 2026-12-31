// SPDX-License-Identifier: GPL-3.0-or-later
//! What is sent about the sensors and the event log: for each sensor a chart of its state and, when its unit has one, a
//! chart of its value; and one chart of the number of events.
//!
//! A chart has the update frequency of the thread that reads its data, and gets one sample for each read that finished.
//! So a slow controller gives sparse points, and one that hangs none.

use std::time::Duration;

use nd_collect_framework::{
    ChartDef, ChartType, Charts, Cx, Devices, Factor, Instance, Table, Tick, Value, dim,
};

use crate::{
    bmc::{State, units},
    collect::{Events, Health, Sensors},
    inventory::Sensor,
    sensor::{self, OTHER_PRIORITY},
};

const SENSORS_PRIORITY: i32 = 90000;
const EVENTS_PRIORITY: i32 = 99002;
const AVAILABILITY_PRIORITY: i32 = 146000;

/// What one update of the charts of a sensor has. None is what the read did not give.
pub struct Sample {
    unit: i32,
    value: Option<i64>,
    divisor: i32,
    state: Option<State>,
}

impl Sample {
    fn value_in(&self, unit: i32) -> Value {
        Value::or_absent(self.value.filter(|_| self.unit == unit))
    }

    fn is_in(&self, state: State) -> Value {
        Value::or_absent(self.state.map(|of| of == state))
    }
}

macro_rules! value_chart {
    ($unit:ident) => {
        ChartDef {
            type_id: "ipmi",
            id: sensor::$unit.id,
            context: sensor::$unit.context,
            family: sensor::$unit.family,
            title: sensor::$unit.title,
            units: sensor::$unit.units,
            // one after the chart of the state
            priority: SENSORS_PRIORITY + 1,
            dims: &[nd_collect_framework::Dim {
                id: sensor::$unit.dimension,
                name: "",
                algorithm: nd_collect_framework::Algorithm::Absolute,
                multiplier: Factor::Fixed(1),
                divisor: Factor::Of(|s: &Sample| s.divisor),
                hidden: false,
                get: |s: &Sample| s.value_in(sensor::$unit.code),
            }],
            ..ChartDef::LINE
        }
    };
}

pub static SENSOR_CHARTS: [ChartDef<Sample>; 8] = [
    ChartDef {
        type_id: "ipmi",
        id: "sensor_state_{}",
        context: "ipmi.sensor_state",
        family: "states",
        title: "IPMI Sensor State",
        units: "state",
        priority: SENSORS_PRIORITY,
        kind: ChartType::Line,
        dims: &[
            dim("nominal").absolute(|s: &Sample| s.is_in(State::Nominal)),
            dim("warning").absolute(|s: &Sample| s.is_in(State::Warning)),
            dim("critical").absolute(|s: &Sample| s.is_in(State::Critical)),
            dim("unknown").absolute(|s: &Sample| s.is_in(State::Unknown)),
        ],
        ..ChartDef::LINE
    },
    value_chart!(CELSIUS),
    value_chart!(FAHRENHEIT),
    value_chart!(VOLTS),
    value_chart!(AMPS),
    value_chart!(RPM),
    value_chart!(WATTS),
    value_chart!(PERCENT),
];

pub static EVENT_CHARTS: [ChartDef<u32>; 1] = [ChartDef {
    type_id: "ipmi",
    id: "events",
    context: "ipmi.sel",
    family: "events",
    title: "IPMI Events",
    units: "events",
    priority: EVENTS_PRIORITY,
    dims: &[dim("events").absolute(|count: &u32| (*count).into())],
    ..ChartDef::AREA
}];

/// That the plugin works: one chart, always at 1.
pub static AVAILABILITY_CHARTS: [ChartDef<()>; 1] = [ChartDef {
    type_id: "netdata",
    id: "freeipmi_availability_status",
    context: "netdata.plugin_availability_status",
    family: "plugins",
    title: "Plugin availability status",
    units: "status",
    priority: AVAILABILITY_PRIORITY,
    dims: &[dim("available").absolute(|(): &()| 1_i64.into())],
    ..ChartDef::LINE
}];

/// What the read that finished at `at` found.
fn sample(sensor: &Sensor, at: Duration) -> Sample {
    let value = sensor
        .value
        .filter(|(_, read)| sensor.charts_value && *read == at)
        .map(|(value, _)| sensor.scaled(value));
    Sample {
        unit: sensor.unit.map_or(units::UNKNOWN, |unit| unit.code),
        value,
        divisor: sensor.divisor(),
        state: (sensor.charts_state && sensor.state_at == at).then_some(sensor.state),
    }
}

/// The same moment, for charts of another update frequency.
fn at_frequency<'a>(cx: &Cx<'a>, every: u32) -> Cx<'a> {
    Cx {
        sink: cx.sink,
        tick: Tick {
            update_every: every,
            ..cx.tick
        },
    }
}

/// The charts of the sensors.
pub struct SensorCharts {
    table: Table<Sample>,
    charts: Devices<String, Charts<Sample>>,
    /// The number of the last read that was sent.
    sent: u64,
}

impl SensorCharts {
    pub fn new(table: Table<Sample>) -> Self {
        Self {
            table,
            charts: Devices::default(),
            sent: 0,
        }
    }

    pub fn update(&mut self, cx: &Cx<'_>, sensors: &Sensors) {
        let Sensors { feed, inventory } = sensors;
        if feed.health != Health::Running || feed.reads == self.sent {
            return;
        }
        self.sent = feed.reads;
        let cx = at_frequency(cx, feed.every);
        let table = &self.table;
        // a sensor that is gone from the inventory has its charts ended
        let _: Result<(), ()> = self.charts.scan(|charts| {
            for (key, sensor) in inventory.sensors() {
                let new = || {
                    let priority = sensor.unit.map_or(OTHER_PRIORITY, |unit| unit.priority);
                    table.charts(
                        Instance::new(key.as_str())
                            .priority(priority)
                            .label("sensor", sensor.name.as_str())
                            .label("type", sensor.kind)
                            .label("component", sensor.component),
                    )
                };
                let sample = sample(sensor, feed.read_at);
                charts.visit(key.as_str(), new).update(&cx, &sample);
            }
            Ok(())
        });
    }
}

/// The chart of the event log.
pub struct EventChart {
    chart: Charts<u32>,
    sent: u64,
}

impl EventChart {
    pub fn new(table: &Table<u32>) -> Self {
        Self {
            chart: table.charts(Instance::default()),
            sent: 0,
        }
    }

    pub fn update(&mut self, cx: &Cx<'_>, events: &Events) {
        let feed = &events.feed;
        if feed.health == Health::Running && feed.reads != self.sent {
            self.sent = feed.reads;
            self.chart
                .update(&at_frequency(cx, feed.every), &events.count);
        }
    }
}

#[cfg(test)]
mod tests;
