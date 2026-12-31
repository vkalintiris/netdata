// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `sensors`: a table with one row for each sensor.
//!
//! All producers of hardware sensors of Netdata answer with the same columns, so a change here has to be made in them too.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use hwmon::Kind;
use nd_plugin::{Answer, function_table};
use nd_text::{
    JsonOptions, JsonWriter,
    fields::{
        self, Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
    },
};

use super::{Sample, Store, Tracked, judge::State};

pub const NAME: &str = "sensors";
pub const HELP: &str =
    "Lists all hardware sensors discovered on this host, with their current readings.";

/// The answer is good for so long.
const SECONDS: u64 = 1;

/// One sensor, as it was read last.
#[derive(Clone, Debug)]
pub struct Row {
    /// The id of the chart of its reading, or else of its state.
    chart: String,
    label: String,
    kind: Kind,
    subsystem: String,
    chip: String,
    feature: String,
    /// NaN when there is none.
    reading: f64,
    state: State,
}

impl Row {
    pub(super) fn new(sensor: &Tracked, sample: &Sample) -> Self {
        let chart = if sensor.judge.has_input() {
            "input"
        } else if sensor.judge.has_average() {
            "average"
        } else {
            "alarm"
        };
        Self {
            chart: format!("sensors.{}_{chart}", sensor.id),
            label: sensor.label().to_owned(),
            kind: sensor.sensor.kind,
            subsystem: sensor.subsystem.clone(),
            chip: sensor.chip_id.clone(),
            feature: sensor.sensor.feature.clone(),
            reading: sample.input.or(sample.average).unwrap_or(f64::NAN),
            state: sample.state,
        }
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

/// The kinds that have a column of their own, which the tiles of the dashboard add up.
const KINDS: [Kind; 5] = [
    Kind::Temperature,
    Kind::Fan,
    Kind::Voltage,
    Kind::Current,
    Kind::Power,
];

fn text<'a>(key: &'a str, name: &'a str, visible: bool) -> Field<'a> {
    let options = FieldOptions {
        visible,
        ..FieldOptions::default()
    };
    function_table::text_column(key, name, options)
}

fn number<'a>(
    key: &'a str,
    name: &'a str,
    units: Option<&'a str>,
    decimal_points: usize,
    summary: FieldSummary,
) -> Field<'a> {
    Field {
        key,
        name,
        kind: FieldType::BarWithInteger,
        transform: FieldTransform::Number,
        decimal_points,
        units,
        sort: FieldSort {
            descending: true,
            fixed: false,
        },
        summary,
        filter: FieldFilter::None,
        ..Field::default()
    }
}

fn columns() -> Vec<Field<'static>> {
    use FieldSummary::{Max, Sum};

    let mut chart = text("Chart", "Per-Sensor Chart ID", true);
    chart.options.unique_key = true;
    chart.options.sticky = true;
    let mut label = text("Label", "Sensor Label", true);
    label.options.full_width = true;
    let mut unit = text("Units", "Reading Units", true);
    unit.options.full_width = true;
    let mut reading = number("Reading", "Current Reading", None, 3, Max);
    reading.options.visible = true;
    let mut count = number("Count", "Sensors Count", Some("sensors"), 0, Sum);
    count.kind = FieldType::Integer;

    vec![
        chart,
        label,
        text("Kind", "Sensor Kind", true),
        text("Subsystem", "Hardware Subsystem", true),
        text("Source", "Discovery Source", false),
        text("Device", "Device / Chip", false),
        text("Sensor", "Sensor Identifier", false),
        reading,
        unit,
        text("State", "Sensor State", true),
        text("Charts", "Charting Mode", false),
        count,
        number(
            "Temperature",
            "Temperature",
            Some("degrees Celsius"),
            2,
            Max,
        ),
        number("Fan", "Fan Speed", Some("rpm"), 0, Max),
        number("Voltage", "Voltage", Some("V"), 3, Max),
        number("Current", "Current", Some("A"), 3, Max),
        number("Power", "Power", Some("W"), 2, Sum),
    ]
}

fn table(rows: &[std::sync::Arc<Row>], hostname: &str, now: i64) -> Vec<u8> {
    let mut json = JsonWriter::new(JsonOptions::default());
    fields::table_begin(&mut json, Some(hostname), 1, HELP);

    json.member_add_array("data");
    for row in rows {
        let state = match row.state {
            State::Clear => "ok",
            other => other.name(),
        };
        json.add_array_item_array();
        for text in [
            &row.chart,
            &row.label,
            kind_name(row.kind),
            &row.subsystem,
            "libsensors",
            &row.chip,
            &row.feature,
        ] {
            json.add_array_item_string(text);
        }
        json.add_array_item_double(row.reading);
        json.add_array_item_string(units(row.kind));
        json.add_array_item_string(state);
        json.add_array_item_string("per-sensor");
        json.add_array_item_uint64(1);
        for kind in KINDS {
            json.add_array_item_double(if row.kind == kind {
                row.reading
            } else {
                f64::NAN
            });
        }
        json.array_close();
    }
    json.array_close();

    function_table::columns(&mut json, &columns());
    json.member_add_string("default_sort_column", "Label");
    function_table::charts(
        &mut json,
        &[
            ("Sensors", &["Count"]),
            ("Temperature", &["Temperature"]),
            ("Fan", &["Fan"]),
            ("Voltage", &["Voltage"]),
            ("Current", &["Current"]),
            ("Power", &["Power"]),
        ],
        &[("Sensors", "Subsystem"), ("Temperature", "Subsystem")],
    );
    json.member_add_object("group_by");
    for (column, name) in [
        ("Kind", "Sensors by Kind"),
        ("Subsystem", "Sensors by Subsystem"),
        ("Source", "Sensors by Discovery Source"),
        ("Device", "Sensors by Device"),
        ("State", "Sensors by State"),
    ] {
        json.member_add_object(column);
        json.member_add_string("name", name);
        json.member_add_array("columns");
        json.add_array_item_string(column);
        json.array_close();
        json.object_close();
    }
    json.object_close();
    fields::finalize_with_expiry(json, now + i64::from(SECONDS as u32))
}

pub fn answer(store: &Store, hostname: &str, at: Instant) -> Answer {
    let rows = store.rows.rows();
    if !rows.is_empty() && store.is_old(at) {
        return Answer::error(
            503,
            "the sensors do not answer, their last readings are old",
        );
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_secs().cast_signed());
    Answer::json(table(&rows, hostname, now), SECONDS)
}
