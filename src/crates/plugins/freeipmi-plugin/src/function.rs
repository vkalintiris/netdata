// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `ipmi-sensors`: a table of all sensors with their last reading and state.

use nd_collect_framework::function_table;
use nd_text::{
    JsonOptions, JsonWriter,
    fields::{
        Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
        FieldVisual, finalize_with_expiry, table_begin,
    },
};

use crate::{bmc::State, inventory::Sensor};

pub const NAME: &str = "ipmi-sensors";
pub const HELP: &str = "Shows IPMI hardware sensor readings including temperatures, voltages, fan speeds, \
                        and component health status.";

fn severity(state: State) -> &'static str {
    match state {
        State::Warning => "warning",
        State::Critical => "critical",
        State::Nominal | State::Unknown => "normal",
    }
}

fn row(json: &mut JsonWriter, sensor: &Sensor) {
    // a value of an earlier read is not the current one
    let reading = sensor
        .value
        .filter(|(_, at)| *at == sensor.state_at)
        .map_or(f64::NAN, |(value, _)| value.as_f64());

    json.add_array_item_array();
    json.add_array_item_string(&sensor.name);
    json.add_array_item_string(sensor.kind);
    json.add_array_item_string(sensor.component);
    json.add_array_item_double(reading);
    json.add_array_item_string_opt(sensor.unit.map(|unit| unit.units));
    json.add_array_item_string(sensor.state.name());
    json.add_array_item_object();
    json.member_add_string("severity", severity(sensor.state));
    json.object_close();
    json.array_close();
}

fn columns(json: &mut JsonWriter) {
    let visible = FieldOptions {
        unique_key: true,
        visible: true,
        ..FieldOptions::default()
    };
    let sensor = FieldOptions {
        sticky: true,
        full_width: true,
        ..visible
    };
    let reading = Field {
        key: "Reading",
        name: "Sensor Current Reading",
        kind: FieldType::Integer,
        visual: FieldVisual::Value,
        transform: FieldTransform::Number,
        decimal_points: 2,
        max: Some(0.0),
        sort: FieldSort {
            descending: true,
            fixed: false,
        },
        summary: FieldSummary::Sum,
        filter: FieldFilter::None,
        options: FieldOptions {
            visible: true,
            ..FieldOptions::default()
        },
        ..Field::default()
    };
    let row_options = Field {
        key: "rowOptions",
        name: "rowOptions",
        kind: FieldType::None,
        visual: FieldVisual::RowOptions,
        sort: FieldSort {
            descending: false,
            fixed: true,
        },
        summary: FieldSummary::Count,
        filter: FieldFilter::None,
        options: FieldOptions {
            dummy: true,
            ..FieldOptions::default()
        },
        ..Field::default()
    };
    let text = function_table::text_column;
    function_table::columns(
        json,
        &[
            text("Sensor", "Sensor Name", sensor),
            text("Type", "Sensor Type", visible),
            text("Component", "Sensor Component", visible),
            reading,
            text("Units", "Sensor Reading Units", visible),
            text("State", "Sensor State", visible),
            row_options,
        ],
    );
}

/// The body of the answer, valid for `update_every` seconds from `now`. A call with the word `info` asks only what
/// parameters there are.
pub fn answer<'a>(
    sensors: impl Iterator<Item = &'a Sensor>,
    info: bool,
    update_every: u32,
    now: i64,
) -> Vec<u8> {
    let mut json = JsonWriter::new(JsonOptions {
        minify: false,
        newline_on_array_items: true,
    });
    table_begin(
        &mut json,
        None,
        update_every.into(),
        "View IPMI sensor readings and its state",
    );
    let expires = now.saturating_add(update_every.into());
    if info {
        json.member_add_array("accepted_params");
        json.array_close();
        json.member_add_array("required_params");
        json.array_close();
        return finalize_with_expiry(json, expires);
    }

    json.member_add_array("data");
    for sensor in sensors.filter(|s| s.charts_value || s.charts_state) {
        row(&mut json, sensor);
    }
    json.array_close();
    columns(&mut json);
    json.member_add_string("default_sort_column", "Type");
    function_table::charts(
        &mut json,
        &[("Sensors", &["Sensor"])],
        &[("Sensors", "Component"), ("Sensors", "State")],
    );
    finalize_with_expiry(json, expires)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{
        bmc::{Reading, Value, reading_type, units},
        inventory::Inventory,
    };

    fn inventory() -> Inventory {
        let mut inventory = Inventory::default();
        let reading = Reading {
            record_id: 1,
            number: 1,
            sensor_type: 1,
            name: "Ambient".into(),
            state: State::Critical,
            units: units::CELSIUS,
            reading_type: reading_type::DOUBLE,
            value: Some(Value::Real(150.0)),
        };
        inventory.update(vec![reading], Duration::ZERO);
        inventory
    }

    #[test]
    fn a_table_of_the_sensors() {
        let body = answer(inventory().sensors().values(), false, 5, 1000);
        let got: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            got["data"],
            serde_json::json!([["Ambient", "Temperature", "Other", 150, "Celsius", "critical", {"severity": "critical"}]])
        );
        assert_eq!(got["status"], 200);
        assert_eq!(got["expires"], 1005);
        assert_eq!(got["columns"]["Reading"]["max"], 0);
        assert_eq!(got["columns"]["rowOptions"]["dummy"], true);
        assert_eq!(got["columns"]["Sensor"]["sticky"], true);
        assert_eq!(got["default_sort_column"], "Type");
        assert_eq!(
            got["charts"]["Sensors"]["columns"],
            serde_json::json!(["Sensor"])
        );
    }

    #[test]
    fn info_has_no_rows() {
        let body = answer(inventory().sensors().values(), true, 5, 1000);
        let got: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(got["data"].is_null());
        assert_eq!(got["accepted_params"], serde_json::json!([]));
    }
}
