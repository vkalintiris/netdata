// SPDX-License-Identifier: GPL-3.0-or-later
//! What the collectors of hardware sensors have in common on all systems: the Function `sensors`, and the chart that counts
//! temperatures by bands. Dashboards add them up over hosts, so they are the same everywhere.

use std::{
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

use nd_base::{ChartType, lock};
use nd_text::{
    JsonOptions, JsonWriter,
    fields::{
        Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
        table_begin,
    },
};

use crate::{
    ChartDef, Value, dim,
    function_table::{self, Published},
};

pub const FUNCTION: &str = "sensors";

/// What the Function says in place of old rows.
pub const TOO_OLD: &str = "the sensors do not answer, their last readings are old";

/// The rows are old when no pass ended for so many intervals, and at least for so long.
const PASSES_MISSED: u32 = 5;
const LEAST_PATIENCE: Duration = Duration::from_secs(10);

/// The kinds that have a column of their own, which the tiles of the dashboard add up. Other kinds may be in a [`Row`].
const KINDS: [&str; 5] = ["temperature", "fan", "voltage", "current", "power"];

/// One sensor, as it was read last.
#[derive(Clone, Debug)]
pub struct Row {
    /// The id of its chart, also when it has none.
    pub chart: String,
    pub label: String,
    pub kind: &'static str,
    pub subsystem: String,
    /// What found it, such as `libsensors`.
    pub source: &'static str,
    pub chip: String,
    pub sensor: String,
    /// NaN when there is none.
    pub reading: f64,
    pub units: &'static str,
    /// `ok`, or what is wrong.
    pub state: &'static str,
    /// Whether it has a chart of its own, or is only part of summaries.
    pub is_charted: bool,
}

/// The sensors that the Function shows.
#[derive(Default)]
pub struct Rows {
    pub rows: Published<Row>,
    /// Until when the rows are those of the sensors now.
    good_until: Mutex<Option<Instant>>,
}

impl Rows {
    /// A pass over the sensors ended now, and the next one is in so many seconds.
    pub fn passed(&self, every: u32) {
        let patience = (Duration::from_secs(every.into()) * PASSES_MISSED).max(LEAST_PATIENCE);
        *self.good_until() = Some(Instant::now() + patience);
    }

    /// Whether there are rows, but the sensors do not answer any more: see [`TOO_OLD`].
    pub fn are_old(&self, now: Instant) -> bool {
        self.good_until().is_some_and(|until| now > until) && !self.rows.rows().is_empty()
    }

    fn good_until(&self) -> MutexGuard<'_, Option<Instant>> {
        lock(&self.good_until)
    }

    /// The answer of the Function, but for its end.
    pub fn table(&self, hostname: &str, help: &str) -> JsonWriter {
        let mut json = JsonWriter::new(JsonOptions::default());
        table_begin(&mut json, Some(hostname), 1, help);

        json.member_add_array("data");
        for row in self.rows.rows() {
            row.write(&mut json);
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
        json
    }
}

impl Row {
    /// In the order of [`columns`].
    fn write(&self, json: &mut JsonWriter) {
        json.add_array_item_array();
        for text in [
            &*self.chart,
            &self.label,
            self.kind,
            &self.subsystem,
            self.source,
            &self.chip,
            &self.sensor,
        ] {
            json.add_array_item_string(text);
        }
        json.add_array_item_double(self.reading);
        json.add_array_item_string(self.units);
        json.add_array_item_string(self.state);
        json.add_array_item_string(if self.is_charted {
            "per-sensor"
        } else {
            "summary"
        });
        json.add_array_item_uint64(1);
        for kind in KINDS {
            json.add_array_item_double(if self.kind == kind {
                self.reading
            } else {
                f64::NAN
            });
        }
        json.array_close();
    }
}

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

/// Temperature sensors by band. A band is named after its exclusive upper bound in degrees Celsius: `40` counts below 40,
/// `50` from 40 to below 50.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bands_end_below_their_names() {
        let band = |celsius| {
            let mut histogram = Histogram::default();
            histogram.add(celsius);
            histogram.0.iter().position(|count| *count == 1)
        };
        for (celsius, expected) in [
            (-5.0, 0),
            (39.9, 0),
            (40.0, 1),
            (80.0, 5),
            (84.9, 5),
            (99.9, 8),
            (100.0, 9),
        ] {
            assert_eq!(band(celsius), Some(expected), "{celsius}");
        }
    }

    #[test]
    fn rows_are_old_after_some_passes_that_did_not_come() {
        let rows = Rows::default();
        rows.passed(1);
        let after = |seconds| Instant::now() + Duration::from_secs(seconds);
        assert!(!rows.are_old(after(100)), "there are none");
        let row = Row {
            chart: "sensors.a".into(),
            label: "A".into(),
            kind: "temperature",
            subsystem: "cpu".into(),
            source: "smc",
            chip: "chip".into(),
            sensor: "a".into(),
            reading: 48.5,
            units: "degrees Celsius",
            state: "ok",
            is_charted: false,
        };
        rows.rows.put("a", row);
        assert!(!rows.are_old(after(5)) && rows.are_old(after(11)));
        rows.passed(10);
        assert!(!rows.are_old(after(49)) && rows.are_old(after(51)));
    }
}
