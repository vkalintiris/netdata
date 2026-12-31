// SPDX-License-Identifier: GPL-3.0-or-later
//! The parts of a Function that answers with a table: rows that a module publishes, columns, and charts over them.
//!
//! An answer is written with [`JsonWriter`](nd_text::JsonWriter): [`table_begin`](nd_text::fields::table_begin), the member
//! `data` with an array for each row, [`columns`] in the same order, `default_sort_column`, [`charts`], `group_by`, and
//! [`finalize_with_expiry`](nd_text::fields::finalize_with_expiry), which programs leave to `Answer::table`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;
use nd_text::{
    JsonWriter,
    fields::{
        Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
        FieldVisual, add_field,
    },
};

/// The rows that a module keeps up to date for its Function, in the order they came. The Function reads them from another
/// thread, so a row holds [`Reading`](crate::Reading)s and no values.
pub struct Published<R>(Mutex<IndexMap<String, Arc<R>>>);

impl<R> Default for Published<R> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<R> Published<R> {
    fn all(&self) -> MutexGuard<'_, IndexMap<String, Arc<R>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn put(&self, key: &str, row: R) {
        let row = Arc::new(row);
        let mut all = self.all();
        match all.get_mut(key) {
            Some(there) => *there = row,
            None => {
                all.insert(key.into(), row);
            }
        }
    }
    pub fn remove(&self, key: &str) {
        self.all().shift_remove(key);
    }
    pub fn clear(&self) {
        self.all().clear();
    }
    pub fn rows(&self) -> Vec<Arc<R>> {
        self.all().values().cloned().collect()
    }
}

/// A column of text. They are filtered by their values.
pub fn text_column<'a>(key: &'a str, name: &'a str, options: FieldOptions) -> Field<'a> {
    Field {
        key,
        name,
        kind: FieldType::String,
        visual: FieldVisual::Value,
        transform: FieldTransform::None,
        summary: FieldSummary::Count,
        filter: FieldFilter::Multiselect,
        options,
        ..Field::default()
    }
}

/// A column of numbers, shown as bars up to `max`.
pub fn bar_column<'a>(
    key: &'a str,
    name: &'a str,
    units: &'a str,
    max: f64,
    visible: bool,
) -> Field<'a> {
    Field {
        key,
        name,
        kind: FieldType::BarWithInteger,
        visual: FieldVisual::Bar,
        transform: FieldTransform::Number,
        decimal_points: 2,
        units: Some(units),
        max: Some(max),
        sort: FieldSort {
            descending: true,
            fixed: false,
        },
        summary: FieldSummary::Sum,
        filter: FieldFilter::None,
        options: FieldOptions {
            visible,
            ..FieldOptions::default()
        },
        ..Field::default()
    }
}

/// The `columns` member.
pub fn columns(json: &mut JsonWriter, fields: &[Field<'_>]) {
    json.member_add_object("columns");
    for (index, field) in fields.iter().enumerate() {
        add_field(json, index, field);
    }
    json.object_close();
}

fn strings(json: &mut JsonWriter, items: &[&str]) {
    for item in items {
        json.add_array_item_string(item);
    }
}

/// The `charts` and `default_charts` members: each chart by name with its columns, all stacked bars.
pub fn charts(json: &mut JsonWriter, charts: &[(&str, &[&str])], defaults: &[(&str, &str)]) {
    json.member_add_object("charts");
    for (name, of) in charts {
        json.member_add_object(name);
        json.member_add_string("name", name);
        json.member_add_string("type", "stacked-bar");
        json.member_add_array("columns");
        strings(json, of);
        json.array_close();
        json.object_close();
    }
    json.object_close();
    json.member_add_array("default_charts");
    for (chart, column) in defaults {
        json.add_array_item_array();
        strings(json, &[chart, column]);
        json.array_close();
    }
    json.array_close();
}
