// SPDX-License-Identifier: GPL-3.0-or-later
//! A table answer: each column says what it is and how a row gives its value, so the two cannot drift apart.

use nd_text::{
    JsonWriter,
    fields::{
        Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
        FieldVisual, add_field,
    },
};

use crate::{Stop, Stopped};

/// One value of a row.
#[derive(Clone, Debug)]
pub(crate) enum Cell {
    Null,
    Uint(u64),
    Int(i64),
    Double(f64),
    Text(String),
    List(Vec<&'static str>),
    /// The member `rowOptions`.
    Severity(&'static str),
}

impl Cell {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }
    fn number(&self) -> Option<f64> {
        match self {
            Self::Uint(v) => Some(*v as f64),
            Self::Int(v) => Some(*v as f64),
            Self::Double(v) => Some(*v),
            _ => None,
        }
    }
    fn write(&self, json: &mut JsonWriter) {
        match self {
            Self::Null => json.add_array_item_null(),
            Self::Uint(v) => json.add_array_item_uint64(*v),
            Self::Int(v) => json.add_array_item_int64(*v),
            Self::Double(v) => json.add_array_item_double(*v),
            Self::Text(v) => json.add_array_item_string(v),
            Self::List(items) => {
                json.add_array_item_array();
                for item in items {
                    json.add_array_item_string(item);
                }
                json.array_close();
            }
            Self::Severity(severity) => {
                json.add_array_item_object();
                json.member_add_string("severity", severity);
                json.object_close();
            }
        }
    }
}

/// What fills a bar or bounds a range filter.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Max {
    No,
    /// The largest value of this column, or zero.
    Largest,
    /// The largest value of another column.
    Of(&'static str),
    Fixed(f64),
}

pub(crate) struct Column<R> {
    /// Its `max` is filled from [`max`](Self::max).
    pub field: Field<'static>,
    pub max: Max,
    pub value: Box<dyn Fn(&R) -> Cell>,
}

impl<R> Column<R> {
    pub fn new(
        key: &'static str,
        name: &'static str,
        kind: FieldType,
        value: impl Fn(&R) -> Cell + 'static,
    ) -> Self {
        let field = Field {
            key,
            name,
            kind,
            summary: FieldSummary::Count,
            ..Field::default()
        };
        Self {
            field,
            max: Max::No,
            value: Box::new(value),
        }
    }
    /// Filtered by its values.
    pub fn text(
        key: &'static str,
        name: &'static str,
        value: impl Fn(&R) -> Cell + 'static,
    ) -> Self {
        Self::new(key, name, FieldType::String, value).filter(FieldFilter::Multiselect)
    }
    /// A number with a range filter, largest first.
    pub fn number(
        key: &'static str,
        name: &'static str,
        value: impl Fn(&R) -> Cell + 'static,
    ) -> Self {
        Self::new(key, name, FieldType::Integer, value)
            .transform(FieldTransform::Number)
            .descending()
            .summary(FieldSummary::Sum)
            .filter(FieldFilter::Range)
            .largest()
    }
    /// A time in milliseconds.
    pub fn time(
        key: &'static str,
        name: &'static str,
        value: impl Fn(&R) -> Cell + 'static,
    ) -> Self {
        Self::new(key, name, FieldType::Timestamp, value)
            .transform(FieldTransform::DatetimeMs)
            .summary(FieldSummary::Max)
            .largest()
    }
    /// A duration in seconds.
    pub fn duration(
        key: &'static str,
        name: &'static str,
        value: impl Fn(&R) -> Cell + 'static,
    ) -> Self {
        Self::new(key, name, FieldType::Duration, value)
            .transform(FieldTransform::DurationSeconds)
            .summary(FieldSummary::Max)
            .largest()
    }
    /// A percentage, shown as a bar.
    pub fn percent(
        key: &'static str,
        name: &'static str,
        decimals: usize,
        value: impl Fn(&R) -> Cell + 'static,
    ) -> Self {
        let mut column = Self::number(key, name, value)
            .visual(FieldVisual::Bar)
            .units("%");
        column.field.decimal_points = decimals;
        column.max = Max::Fixed(100.0);
        column
    }

    pub fn visual(mut self, visual: FieldVisual) -> Self {
        self.field.visual = visual;
        self
    }
    pub fn transform(mut self, transform: FieldTransform) -> Self {
        self.field.transform = transform;
        self
    }
    pub fn units(mut self, units: &'static str) -> Self {
        self.field.units = Some(units);
        self
    }
    pub fn descending(mut self) -> Self {
        self.field.sort = FieldSort {
            descending: true,
            fixed: false,
        };
        self
    }
    pub fn ascending(mut self) -> Self {
        self.field.sort = FieldSort::default();
        self
    }
    pub fn fixed(mut self) -> Self {
        self.field.sort.fixed = true;
        self
    }
    pub fn summary(mut self, summary: FieldSummary) -> Self {
        self.field.summary = summary;
        self
    }
    pub fn filter(mut self, filter: FieldFilter) -> Self {
        self.field.filter = filter;
        self
    }
    pub fn options(mut self, options: FieldOptions) -> Self {
        self.field.options = options;
        self
    }
    pub fn visible(mut self) -> Self {
        self.field.options.visible = true;
        self
    }
    pub fn largest(mut self) -> Self {
        self.max = Max::Largest;
        self
    }
    pub fn max(mut self, max: Max) -> Self {
        self.max = max;
        self
    }
}

/// Writes the members `data` and `columns`.
pub(crate) fn write<R>(
    json: &mut JsonWriter,
    columns: &[Column<R>],
    rows: &[R],
    stop: Stop<'_>,
) -> Result<(), Stopped> {
    let mut largest = vec![0.0_f64; columns.len()];
    json.member_add_array("data");
    for row in rows {
        if stop() {
            return Err(Stopped);
        }
        json.add_array_item_array();
        for (column, largest) in columns.iter().zip(&mut largest) {
            let cell = (column.value)(row);
            if let Some(number) = cell.number() {
                *largest = largest.max(number);
            }
            cell.write(json);
        }
        json.array_close();
    }
    json.array_close();

    json.member_add_object("columns");
    for (index, column) in columns.iter().enumerate() {
        let of = |key| {
            let at = columns.iter().position(|c| c.field.key == key)?;
            largest.get(at).copied()
        };
        let mut field = column.field;
        field.max = match column.max {
            Max::No => None,
            Max::Largest => largest.get(index).copied(),
            Max::Of(key) => of(key),
            Max::Fixed(max) => Some(max),
        };
        add_field(json, index, &field);
    }
    json.object_close();
    Ok(())
}

/// A member that is an array of texts.
pub(crate) fn strings(json: &mut JsonWriter, key: &str, items: &[&str]) {
    json.member_add_array(key);
    for item in items {
        json.add_array_item_string(item);
    }
    json.array_close();
}

/// The member `default_charts`.
pub(crate) fn default_charts(json: &mut JsonWriter, charts: &[&[&str]]) {
    json.member_add_array("default_charts");
    for chart in charts {
        json.add_array_item_array();
        for item in *chart {
            json.add_array_item_string(item);
        }
        json.array_close();
    }
    json.array_close();
}
