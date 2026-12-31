// SPDX-License-Identifier: GPL-3.0-or-later
//! The parts that the tables have in common.

use nd_plugin::function_table::columns;
use nd_text::{
    JsonOptions, JsonWriter,
    fields::{
        Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
        table_begin,
    },
};

use crate::{
    cell::{Cell, Get},
    limits::{Limits, Stop},
};

/// What a column is, and how a row fills it.
pub struct Column<R> {
    pub field: Field<'static>,
    pub get: Get<R>,
    /// The largest number of the column goes into its description, for filters by range.
    pub has_max: bool,
}

impl<R> Column<R> {
    pub fn new(field: Field<'static>, get: fn(&R) -> Cell<'_>) -> Self {
        Self {
            field,
            get: Get::Value(get),
            has_max: false,
        }
    }
    pub fn with_max(self) -> Self {
        Self {
            has_max: true,
            ..self
        }
    }
}

/// A column of text that is filtered by its values.
pub const TEXT: Field<'static> = Field {
    key: "",
    name: "",
    kind: FieldType::String,
    visual: nd_text::fields::FieldVisual::Value,
    transform: FieldTransform::None,
    decimal_points: 0,
    units: None,
    max: None,
    sort: FieldSort {
        descending: false,
        fixed: false,
    },
    pointer_to: None,
    summary: FieldSummary::Count,
    filter: FieldFilter::Multiselect,
    options: VISIBLE,
    default_value: None,
};

pub const HIDDEN: FieldOptions = FieldOptions {
    unique_key: false,
    visible: false,
    sticky: false,
    full_width: false,
    wrap: false,
    dummy: false,
    expanded_filter: false,
};
pub const VISIBLE: FieldOptions = FieldOptions {
    visible: true,
    ..HIDDEN
};
/// A visible column that takes the room it needs.
pub const WIDE: FieldOptions = FieldOptions {
    full_width: true,
    ..VISIBLE
};
/// A visible column that stays in place when the others move.
pub const STICKY: FieldOptions = FieldOptions {
    sticky: true,
    ..VISIBLE
};
pub const DESCENDING: FieldSort = FieldSort {
    descending: true,
    fixed: false,
};

/// Begins a table that is asked for again after `every` seconds.
pub fn begin(every: u32, help: &str) -> JsonWriter {
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    table_begin(&mut json, None, every.into(), help);
    json
}

/// The members `data` and `columns`.
pub fn rows<R>(
    json: &mut JsonWriter,
    mut table: Vec<Column<R>>,
    rows: impl Iterator<Item = R>,
    limits: &Limits<'_>,
) -> Result<(), Stop> {
    json.member_add_array("data");
    for (step, row) in rows.enumerate() {
        limits.check_step(step)?;
        limits.check_size(json.as_bytes().len())?;
        json.add_array_item_array();
        for column in &mut table {
            let cell = column.get.of(&row);
            let number = match cell {
                Cell::Number(number) => Some(number as f64),
                Cell::Decimal(number) => Some(number),
                Cell::None | Cell::Text(_) => None,
            };
            if column.has_max && number > column.field.max {
                column.field.max = number;
            }
            match cell {
                Cell::None => json.add_array_item_null(),
                Cell::Number(number) => json.add_array_item_uint64(number),
                Cell::Decimal(number) => json.add_array_item_double(number),
                Cell::Text(text) => json.add_array_item_string(&*text),
            }
        }
        json.array_close();
    }
    json.array_close();
    let fields: Vec<Field> = table.iter().map(|column| column.field).collect();
    columns(json, &fields);
    Ok(())
}

pub fn strings(json: &mut JsonWriter, key: &str, items: &[&str]) {
    json.member_add_array(key);
    for item in items {
        json.add_array_item_string(item);
    }
    json.array_close();
}

/// The member `group_by`: columns by which the rows can be put together, with the names to show.
pub fn group_by(json: &mut JsonWriter, columns: &[(&str, &str)]) {
    json.member_add_object("group_by");
    for (column, name) in columns {
        json.member_add_object(column);
        json.member_add_string("name", name);
        strings(json, "columns", &[column]);
        json.object_close();
    }
    json.object_close();
}
