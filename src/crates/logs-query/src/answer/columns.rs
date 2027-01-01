// SPDX-License-Identifier: GPL-3.0-or-later
//! The columns of a table.

use super::facets::has_values;
use super::{Found, TableRow};
use crate::presentation::{ColumnStyle, Presentation};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub(super) const TIMESTAMP: &str = "timestamp";
pub(super) const ROW_OPTIONS: &str = "rowOptions";

/// The columns of a table, in their order.
pub struct Columns {
    names: Vec<String>,
    json: Map<String, Value>,
}

impl Columns {
    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub(super) fn into_json(self) -> Value {
        Value::Object(self.json)
    }
}

impl<R: TableRow> Found<'_, R> {
    pub fn columns(&self, presentation: &dyn Presentation) -> Columns {
        let request = self.request;
        let facets = string_fields(&self.reported_facets());
        let mut names = vec![TIMESTAMP.to_string(), ROW_OPTIONS.to_string()];
        // What the user asked for comes first.
        if request.facets_are_requested {
            push_all_unique(&mut names, &facets);
        }
        push_all_unique(&mut names, &self.function.default_columns);
        push_all_unique(&mut names, &facets);
        push_all_unique(&mut names, &request.histogram);
        push_all_unique(&mut names, self.fields);
        for (field, values) in self.facets {
            if has_values(values) {
                push_unique(&mut names, &String::from_utf8_lossy(field));
            }
        }
        for row in self.rows {
            push_all_unique(&mut names, row.fields().keys());
        }
        let json = names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.clone(), column_json(name, index, presentation)))
            .collect();
        Columns { names, json }
    }
}

fn column_json(name: &str, index: usize, presentation: &dyn Presentation) -> Value {
    let is_timestamp = name == TIMESTAMP;
    let is_row_options = name == ROW_OPTIONS;
    let style = if is_timestamp || is_row_options {
        ColumnStyle {
            visible: is_timestamp,
            ..ColumnStyle::default()
        }
    } else {
        presentation.column(name)
    };
    let (column_type, transform) = match name {
        TIMESTAMP => ("timestamp", "datetime_usec"),
        ROW_OPTIONS => ("none", "none"),
        _ if style.is_xml => ("string", "xml"),
        _ => ("string", "none"),
    };
    let mut column = json!({
        "index": index,
        "unique_key": is_timestamp,
        "name": if is_timestamp { "Timestamp" } else { name },
        "visible": style.visible,
        "type": column_type,
        "visualization": if is_row_options { "rowOptions" } else { "value" },
        "value_options": {
            "transform": transform,
            "decimal_points": 0,
            "default_value": (!is_timestamp && !is_row_options).then_some("-"),
        },
        "sort": if is_timestamp { "descending" } else { "ascending" },
        "sortable": false,
        "sticky": false,
        "summary": "count",
        "filter": if style.is_facet { "facet" } else { "none" },
        "full_width": style.full_width,
        "wrap": !is_row_options,
        "default_expanded_filter": style.expanded_filter,
    });
    if is_row_options {
        column["dummy"] = Value::Bool(true);
    }
    column
}

fn push_all_unique<T: AsRef<str>>(target: &mut Vec<String>, values: impl IntoIterator<Item = T>) {
    for value in values {
        push_unique(target, value.as_ref());
    }
}

pub(super) fn push_unique(target: &mut Vec<String>, value: &str) {
    if !target.iter().any(|existing| existing == value) {
        target.push(value.to_string());
    }
}

pub(super) fn string_fields(fields: &[Vec<u8>]) -> Vec<String> {
    fields
        .iter()
        .filter_map(|field| String::from_utf8(field.clone()).ok())
        .collect()
}

/// Fields in the order the dashboard lists them: by name, without the leading underscores.
pub(super) fn display_order(fields: &[String]) -> BTreeMap<String, usize> {
    let mut sorted = fields.to_vec();
    sorted.sort_by_cached_key(|field| reorder_key(field));
    sorted
        .into_iter()
        .enumerate()
        .map(|(index, field)| (field, index + 1))
        .collect()
}

pub(super) fn reorder_key(value: &str) -> String {
    value
        .trim_start_matches(|character: char| character.is_ascii_punctuation())
        .to_ascii_lowercase()
}
