// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of a sensor (its reading, its average, its state), and the histogram of temperatures.

use hwmon::Kind;
use nd_plugin::{ChartDef, ChartType, Dim, Value, dim};

use super::judge::{Sample, State};

/// Readings are sent with four decimals.
const PRECISION: i32 = 10_000;

fn scaled(value: Option<f64>) -> Value {
    value.map_or(Value::Gap, |value| Value::scaled(value, PRECISION.into()))
}

fn flag(sample: &Sample, state: State) -> Value {
    if sample.can_be(state) {
        Value::Is((sample.state == state).into())
    } else {
        Value::Absent
    }
}

const INPUT: &[Dim<Sample>] = &[dim("input")
    .scale(1, PRECISION)
    .absolute(|s: &Sample| scaled(s.input))];
const AVERAGE: &[Dim<Sample>] = &[dim("average")
    .scale(1, PRECISION)
    .absolute(|s: &Sample| scaled(s.average))];
const STATES: &[Dim<Sample>] = &[
    dim("clear").absolute(|s| flag(s, State::Clear)),
    dim("warning").absolute(|s| flag(s, State::Warning)),
    dim("cap").absolute(|s| flag(s, State::Cap)),
    dim("alarm").absolute(|s| flag(s, State::Alarm)),
    dim("critical").absolute(|s| flag(s, State::Critical)),
    dim("emergency").absolute(|s| flag(s, State::Emergency)),
    dim("fault").absolute(|s| flag(s, State::Fault)),
];

macro_rules! sensor_charts {
    ($name:ident, $context:literal, $family:literal, $title:literal, $units:literal, $priority:literal) => {
        static $name: [ChartDef<Sample>; 3] = [
            ChartDef {
                type_id: "sensors",
                id: "{}_input",
                context: concat!("system.hw.sensor.", $context, ".input"),
                family: $family,
                title: $title,
                units: $units,
                priority: $priority,
                dims: INPUT,
                ..ChartDef::LINE
            },
            ChartDef {
                type_id: "sensors",
                id: "{}_average",
                context: concat!("system.hw.sensor.", $context, ".average"),
                family: $family,
                title: concat!($title, " Average"),
                units: $units,
                priority: $priority + 1,
                dims: AVERAGE,
                ..ChartDef::LINE
            },
            ChartDef {
                type_id: "sensors",
                id: "{}_alarm",
                context: concat!("system.hw.sensor.", $context, ".alarm"),
                family: $family,
                title: concat!($title, " Alarm Status"),
                units: "status",
                priority: $priority + 2,
                dims: STATES,
                ..ChartDef::LINE
            },
        ];
    };
}

sensor_charts!(
    TEMPERATURE,
    "temperature",
    "Temperature",
    "Sensor Temperature",
    "degrees Celsius",
    70000
);
sensor_charts!(
    VOLTAGE,
    "voltage",
    "Voltage",
    "Sensor Voltage",
    "Volts",
    70002
);
sensor_charts!(
    CURRENT,
    "current",
    "Current",
    "Sensor Current",
    "Amperes",
    70003
);
sensor_charts!(
    HUMIDITY,
    "humidity",
    "Humidity",
    "Sensor Humidity",
    "percentage",
    70004
);
sensor_charts!(
    FAN,
    "fan",
    "Fan",
    "Sensor Fan Speed",
    "rotations per minute",
    70005
);
sensor_charts!(POWER, "power", "Power", "Sensor Power", "Watts", 70006);
sensor_charts!(ENERGY, "energy", "Energy", "Sensor Energy", "Joules", 70007);
// a switch has a state and nothing to measure
static INTRUSION: [ChartDef<Sample>; 1] = [ChartDef {
    type_id: "sensors",
    id: "{}_alarm",
    context: "system.hw.sensor.intrusion.alarm",
    family: "Intrusion",
    title: "Sensor Intrusion Alarm Status",
    units: "status",
    priority: 70010,
    dims: STATES,
    ..ChartDef::LINE
}];

pub fn of(kind: Kind) -> &'static [ChartDef<Sample>] {
    match kind {
        Kind::Temperature => &TEMPERATURE,
        Kind::Voltage => &VOLTAGE,
        Kind::Current => &CURRENT,
        Kind::Humidity => &HUMIDITY,
        Kind::Fan => &FAN,
        Kind::Power => &POWER,
        Kind::Energy => &ENERGY,
        Kind::Intrusion => &INTRUSION,
    }
}

/// Temperature sensors by band. A band is named after its exclusive upper bound in degrees Celsius: `40` counts below 40,
/// `50` from 40 to below 50. All producers of this context use the same bands, so that they can be added up.
#[derive(Debug, Default)]
pub struct Histogram([u32; 10]);

const BOUNDS: [f64; 9] = [40.0, 50.0, 60.0, 70.0, 80.0, 85.0, 90.0, 95.0, 100.0];

impl Histogram {
    pub fn add(&mut self, celsius: f64) {
        let band = BOUNDS.iter().take_while(|bound| celsius >= **bound).count();
        if let Some(count) = self.0.get_mut(band) {
            *count += 1;
        }
    }
    fn band<const N: usize>(&self) -> Value {
        Value::or_absent(self.0.get(N).copied())
    }
}

pub static HISTOGRAM: [ChartDef<Histogram>; 1] = [ChartDef {
    type_id: "sensors",
    id: "temperature_histogram",
    context: "system.hw.sensor.temperature.histogram",
    family: "Temperature",
    title: "Temperature Sensors Distribution",
    units: "sensors",
    priority: 69990,
    kind: ChartType::Heatmap,
    // no chart on hosts without a temperature
    when: Some(|h| h.0.iter().any(|count| *count > 0)),
    dims: &[
        dim("40").absolute(Histogram::band::<0>),
        dim("50").absolute(Histogram::band::<1>),
        dim("60").absolute(Histogram::band::<2>),
        dim("70").absolute(Histogram::band::<3>),
        dim("80").absolute(Histogram::band::<4>),
        dim("85").absolute(Histogram::band::<5>),
        dim("90").absolute(Histogram::band::<6>),
        dim("95").absolute(Histogram::band::<7>),
        dim("100").absolute(Histogram::band::<8>),
        dim("+Inf").absolute(Histogram::band::<9>),
    ],
    ..ChartDef::LINE
}];
