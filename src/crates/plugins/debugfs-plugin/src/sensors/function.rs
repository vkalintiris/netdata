// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `sensors`: a table with one row for each sensor. Its columns are those of all systems.

use std::time::Instant;

use hwmon::Kind;
use nd_plugin::{
    Answer,
    hw_sensors::{self, Row},
};

use super::{Sample, Store, Tracked, judge::State};

pub const NAME: &str = hw_sensors::FUNCTION;
pub const HELP: &str =
    "Lists all hardware sensors discovered on this host, with their current readings.";

/// The answer is good for so long.
const SECONDS: u64 = 1;

/// One sensor, as it was read last. Its chart is that of its reading, or else of its state.
pub(super) fn row(sensor: &Tracked, sample: &Sample) -> Row {
    let chart = if sensor.judge.has_input() {
        "input"
    } else if sensor.judge.has_average() {
        "average"
    } else {
        "alarm"
    };
    let kind = sensor.sensor.kind;
    Row {
        chart: format!("sensors.{}_{chart}", sensor.id),
        label: sensor.label().to_owned(),
        kind: kind_name(kind),
        subsystem: sensor.subsystem.clone(),
        source: "libsensors",
        chip: sensor.chip_id.clone(),
        sensor: sensor.sensor.feature.clone(),
        reading: sample.input.or(sample.average).unwrap_or(f64::NAN),
        units: units(kind),
        state: match sample.state {
            State::Clear => "ok",
            other => other.name(),
        },
        is_charted: true,
    }
}

/// The names of kinds and units here are those of all platforms.
fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Current => "current",
        other => other.name(),
    }
}

fn units(kind: Kind) -> &'static str {
    match kind {
        Kind::Voltage => "V",
        Kind::Fan => "rotations per minute",
        Kind::Temperature => "degrees Celsius",
        Kind::Power => "W",
        Kind::Energy => "Joules",
        Kind::Current => "A",
        Kind::Humidity => "percentage",
        Kind::Intrusion => "",
    }
}

pub fn answer(store: &Store, hostname: &str, at: Instant) -> Answer {
    if store.shown.are_old(at) {
        return Answer::error(503, hw_sensors::TOO_OLD);
    }
    Answer::table(store.shown.table(hostname, HELP), SECONDS)
}
