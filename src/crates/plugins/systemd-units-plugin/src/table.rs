// SPDX-License-Identifier: GPL-3.0-or-later
//! The table of the response, as `FUNCTION_UI_SCHEMA.json` describes it.

use crate::severity::{self, Severity};
use crate::unit::Unit;
use serde_json::{Map, Value, json};

pub(crate) const DESCRIPTION: &str = "View the status of systemd units";

/// Seconds between the refreshes of the dashboard.
const UPDATE_EVERY: u64 = 10;

#[derive(Clone, Copy)]
struct Column {
    key: &'static str,
    name: &'static str,
    kind: &'static str,
    visualization: &'static str,
    filter: &'static str,
    unique_key: bool,
    visible: bool,
    sortable: bool,
    full_width: bool,
    wrap: bool,
    expanded_filter: bool,
    dummy: bool,
}

impl Column {
    const fn text(key: &'static str, name: &'static str) -> Self {
        Self {
            key,
            name,
            kind: "string",
            visualization: "value",
            filter: "none",
            unique_key: false,
            visible: false,
            sortable: true,
            full_width: false,
            wrap: false,
            expanded_filter: false,
            dummy: false,
        }
    }

    const fn integer(key: &'static str, name: &'static str) -> Self {
        Self {
            kind: "integer",
            ..Self::text(key, name)
        }
    }

    const fn visible(self) -> Self {
        Self {
            visible: true,
            ..self
        }
    }

    const fn wrap(self) -> Self {
        Self { wrap: true, ..self }
    }

    const fn full_width(self) -> Self {
        Self {
            full_width: true,
            ..self
        }
    }

    const fn multiselect(self) -> Self {
        Self {
            filter: "multiselect",
            ..self
        }
    }

    /// A state that the dashboard offers to filter by without being asked.
    const fn state(key: &'static str, name: &'static str) -> Self {
        Self {
            expanded_filter: true,
            ..Self::text(key, name).visible().multiselect()
        }
    }

    fn json(&self, index: usize) -> Value {
        let mut column = json!({
            "index": index,
            "unique_key": self.unique_key,
            "name": self.name,
            "visible": self.visible,
            "type": self.kind,
            "visualization": self.visualization,
            "value_options": {"transform": "none", "decimal_points": 0, "default_value": null},
            "sort": "ascending",
            "sortable": self.sortable,
            "sticky": false,
            "summary": "count",
            "filter": self.filter,
            "full_width": self.full_width,
            "wrap": self.wrap,
            "default_expanded_filter": self.expanded_filter,
        });
        if self.dummy {
            column["dummy"] = json!(true);
        }
        column
    }
}

/// The columns, in the order of the values of a row.
const COLUMNS: [Column; 19] = [
    Column {
        unique_key: true,
        ..Column::text("id", "Unit ID").visible().wrap().full_width()
    },
    Column {
        kind: "none",
        visualization: "rowOptions",
        sortable: false,
        dummy: true,
        ..Column::text("rowOptions", "rowOptions")
    },
    Column::state("type", "Unit Type"),
    Column::text("description", "Unit Description")
        .visible()
        .wrap()
        .full_width(),
    Column::state("loadState", "Unit Load State"),
    Column::state("activeState", "Unit Active State"),
    Column::state("subState", "Unit Sub State"),
    Column::text("following", "Unit Following").wrap(),
    Column::text("path", "Unit Path").wrap().full_width(),
    Column::integer("jobId", "Unit Job ID"),
    Column::text("jobType", "Unit Job Type").multiselect(),
    Column::text("jobPath", "Unit Job Path").wrap().full_width(),
    Column::text("ServiceType", "Service Type")
        .visible()
        .wrap()
        .multiselect(),
    Column::text("Result", "Result")
        .visible()
        .wrap()
        .multiselect(),
    Column::text("Enabled", "Unit File State")
        .wrap()
        .multiselect(),
    Column::text("Preset", "Unit File Preset")
        .wrap()
        .multiselect(),
    Column::text("FreezerState", "Freezer State")
        .wrap()
        .multiselect(),
    Column::integer("priority", "Priority"),
    Column::integer("count", "Count"),
];

/// What the dashboard shows for a value that systemd did not give.
fn or_dash(value: &str) -> &str {
    if value.is_empty() { "-" } else { value }
}

fn row(unit: &Unit, severity: Severity, priority: u64) -> Value {
    let properties = &unit.properties;
    let optional =
        |value: &Option<String>| or_dash(value.as_deref().unwrap_or_default()).to_string();
    json!([
        or_dash(&unit.id),
        {"severity": severity.name()},
        or_dash(unit.suffix()),
        or_dash(&unit.description),
        or_dash(&unit.load_state),
        or_dash(&unit.active_state),
        or_dash(&unit.sub_state),
        or_dash(&unit.following),
        or_dash(&unit.path),
        unit.job_id,
        or_dash(&unit.job_type),
        or_dash(&unit.job_path),
        optional(&properties.service_type),
        optional(&properties.result),
        optional(&properties.unit_file_state),
        optional(&properties.unit_file_preset),
        optional(&properties.freezer_state),
        priority,
        1,
    ])
}

/// The response with the units; `expires` is in Unix seconds.
pub(crate) fn response(units: &[Unit], expires: u64) -> Value {
    let severities: Vec<Severity> = units.iter().map(severity::severity).collect();
    let priorities = severity::priorities(units, &severities);
    let data: Vec<Value> = units
        .iter()
        .zip(severities)
        .zip(priorities)
        .map(|((unit, severity), priority)| row(unit, severity, priority))
        .collect();
    let columns: Map<String, Value> = COLUMNS
        .iter()
        .enumerate()
        .map(|(index, column)| (column.key.to_string(), column.json(index)))
        .collect();
    json!({
        "status": 200,
        "type": "table",
        "update_every": UPDATE_EVERY,
        "has_history": false,
        "help": DESCRIPTION,
        "data": data,
        "columns": columns,
        "default_sort_column": "priority",
        "charts": {
            "count": {"name": "count", "type": "stacked-bar", "columns": ["count"]},
        },
        "default_charts": [["count", "activeState"], ["count", "subState"]],
        "group_by": {
            "type": {
                "name": "Top Down Tree",
                "columns": ["type", "loadState", "activeState", "subState"],
            },
            "subState": {
                "name": "Bottom Up Tree",
                "columns": ["subState", "activeState", "loadState", "type"],
            },
        },
        "expires": expires,
    })
}

/// The answer to `info`. The dashboard may send its later requests as `POST`, and there are no
/// parameters for it to offer.
pub(crate) fn info() -> Value {
    json!({
        "v": 3,
        "status": 200,
        "type": "table",
        "has_history": false,
        "help": DESCRIPTION,
        "accepted_params": [],
        "required_params": [],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit::Properties;

    #[test]
    fn a_row_has_a_value_for_every_column() {
        let unit = Unit {
            id: "a.service".to_string(),
            description: "A".to_string(),
            load_state: "loaded".to_string(),
            active_state: "active".to_string(),
            sub_state: "running".to_string(),
            path: "/org/freedesktop/systemd1/unit/a_2eservice".to_string(),
            job_path: "/".to_string(),
            properties: Properties {
                service_type: Some("simple".to_string()),
                unit_file_preset: Some(String::new()),
                ..Properties::default()
            },
            ..Unit::default()
        };
        let response = response(&[unit], 100);
        assert_eq!(
            response["data"],
            json!([[
                "a.service",
                {"severity": "normal"},
                "service",
                "A",
                "loaded",
                "active",
                "running",
                "-",
                "/org/freedesktop/systemd1/unit/a_2eservice",
                0,
                "-",
                "/",
                "simple",
                "-",
                "-",
                "-",
                "-",
                // Normal is rank 3 of 5; services come first among the types.
                36,
                1
            ]])
        );
        let columns = response["columns"].as_object().unwrap();
        assert_eq!(columns.len(), response["data"][0].as_array().unwrap().len());
        for (index, (key, column)) in columns.iter().enumerate() {
            assert_eq!(column["index"], index, "{key}");
        }
        assert_eq!(response["expires"], 100);
    }
}
