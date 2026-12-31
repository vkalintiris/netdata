// SPDX-License-Identifier: GPL-3.0-or-later
//! The table of the response, as `FUNCTION_UI_SCHEMA.json` describes it.

use crate::severity::{self, Severity};
use crate::unit::{FREEZER_STATE, Holders, Kind, Property, Unit};
use serde_json::{Map, Value, json};

pub(crate) const DESCRIPTION: &str = "View the status of systemd units";

/// Seconds between the refreshes of the dashboard.
const UPDATE_EVERY: u64 = 10;

/// What the value of a column is taken from.
#[derive(Clone, Copy)]
struct Row<'a> {
    unit: &'a Unit,
    severity: Severity,
    priority: u64,
}

#[derive(Clone, Copy)]
enum Source {
    /// What is known of every unit.
    Known(fn(&Row) -> Value),
    /// A property that systemd is asked for.
    Asked(Property),
}

#[derive(Clone, Copy)]
struct Column {
    key: &'static str,
    name: &'static str,
    source: Source,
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
    const fn new(key: &'static str, name: &'static str, source: Source) -> Self {
        Self {
            key,
            name,
            source,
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

    const fn text(key: &'static str, name: &'static str, value: fn(&Row) -> Value) -> Self {
        Self::new(key, name, Source::Known(value))
    }

    const fn integer(key: &'static str, name: &'static str, value: fn(&Row) -> Value) -> Self {
        Self {
            kind: "integer",
            ..Self::text(key, name, value)
        }
    }

    const fn property(key: &'static str, name: &'static str, property: Property) -> Self {
        Self::new(key, name, Source::Asked(property))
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
    const fn state(key: &'static str, name: &'static str, value: fn(&Row) -> Value) -> Self {
        Self {
            expanded_filter: true,
            ..Self::text(key, name, value).visible().multiselect()
        }
    }

    fn value(&self, row: &Row) -> Value {
        match self.source {
            Source::Known(value) => value(row),
            Source::Asked(property) => or_dash(row.unit.property(&property).unwrap_or_default()),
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

/// What the dashboard shows for a value that systemd did not give.
fn or_dash(value: &str) -> Value {
    Value::from(if value.is_empty() { "-" } else { value })
}

/// The columns, in the order of the values of a row. A new one needs only its entry here: a
/// property that an entry names is asked of systemd.
const COLUMNS: &[Column] = &[
    Column {
        unique_key: true,
        ..Column::text("id", "Unit ID", |row| or_dash(&row.unit.id))
            .visible()
            .wrap()
            .full_width()
    },
    Column {
        kind: "none",
        visualization: "rowOptions",
        sortable: false,
        dummy: true,
        ..Column::text(
            "rowOptions",
            "rowOptions",
            |row| json!({"severity": row.severity.name()}),
        )
    },
    Column::state("type", "Unit Type", |row| or_dash(row.unit.suffix())),
    Column::text("description", "Unit Description", |row| {
        or_dash(&row.unit.description)
    })
    .visible()
    .wrap()
    .full_width(),
    Column::state("loadState", "Unit Load State", |row| {
        or_dash(&row.unit.load_state)
    }),
    Column::state("activeState", "Unit Active State", |row| {
        or_dash(&row.unit.active_state)
    }),
    Column::state("subState", "Unit Sub State", |row| {
        or_dash(&row.unit.sub_state)
    }),
    Column::text("following", "Unit Following", |row| {
        or_dash(&row.unit.following)
    })
    .wrap(),
    Column::text("path", "Unit Path", |row| or_dash(&row.unit.path))
        .wrap()
        .full_width(),
    Column::integer("jobId", "Unit Job ID", |row| row.unit.job_id.into()),
    Column::text("jobType", "Unit Job Type", |row| {
        or_dash(&row.unit.job_type)
    })
    .multiselect(),
    Column::text("jobPath", "Unit Job Path", |row| {
        or_dash(&row.unit.job_path)
    })
    .wrap()
    .full_width(),
    // For a mount it is the type of its file system.
    Column::property(
        "ServiceType",
        "Service Type",
        Property {
            name: "Type",
            of: Holders::Only(&[Kind::Service, Kind::Mount]),
        },
    )
    .visible()
    .wrap()
    .multiselect(),
    Column::property(
        "Result",
        "Result",
        Property {
            name: "Result",
            of: Holders::Only(&[
                Kind::Service,
                Kind::Mount,
                Kind::Swap,
                Kind::Socket,
                Kind::Automount,
                Kind::Timer,
                Kind::Path,
                Kind::Scope,
            ]),
        },
    )
    .visible()
    .wrap()
    .multiselect(),
    Column::property(
        "Enabled",
        "Unit File State",
        Property {
            name: "UnitFileState",
            of: Holders::EveryUnit,
        },
    )
    .wrap()
    .multiselect(),
    Column::property(
        "Preset",
        "Unit File Preset",
        Property {
            name: "UnitFilePreset",
            of: Holders::EveryUnit,
        },
    )
    .wrap()
    .multiselect(),
    Column::property("FreezerState", "Freezer State", FREEZER_STATE)
        .wrap()
        .multiselect(),
    Column::integer("priority", "Priority", |row| row.priority.into()),
    Column::integer("count", "Count", |_| 1.into()),
];

/// The properties that the columns show.
pub(crate) fn properties() -> Vec<Property> {
    COLUMNS
        .iter()
        .filter_map(|column| match column.source {
            Source::Asked(property) => Some(property),
            Source::Known(_) => None,
        })
        .collect()
}

/// The response with the units; `expires` is in Unix seconds.
pub(crate) fn response(units: &[Unit], expires: u64) -> Value {
    let severities: Vec<Severity> = units.iter().map(severity::severity).collect();
    let priorities = severity::priorities(units, &severities);
    let data: Vec<Value> = units
        .iter()
        .zip(severities)
        .zip(priorities)
        .map(|((unit, severity), priority)| {
            let row = Row {
                unit,
                severity,
                priority,
            };
            COLUMNS.iter().map(|column| column.value(&row)).collect()
        })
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
            properties: [("Type", "simple"), ("UnitFilePreset", "")]
                .map(|(name, value)| (name, value.to_string()))
                .into(),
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
