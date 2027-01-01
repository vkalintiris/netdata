// SPDX-License-Identifier: GPL-3.0-or-later
//! How the fields and values of a table look.

use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The values of the fields of a row. A row may have a field more than once.
pub type Fields = BTreeMap<String, Vec<Vec<u8>>>;

/// The value that is shown and counted for a field that a row has more than once.
/// An empty value is the same as no value.
pub fn last_value<'a>(fields: &'a Fields, field: &str) -> Option<&'a [u8]> {
    fields
        .get(field)
        .and_then(|values| values.last())
        .map(Vec::as_slice)
        .filter(|value| !value.is_empty())
}

/// Where a value is shown.
#[derive(Debug, Clone, Copy)]
pub enum Scope {
    Data,
    Facet,
    Histogram,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ColumnStyle {
    pub visible: bool,
    /// Users can filter by its values.
    pub is_facet: bool,
    pub full_width: bool,
    /// The filter is open from the start.
    pub expanded_filter: bool,
    pub is_xml: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionOrder {
    /// By value, as numbers when all of them are.
    Value,
    /// By the text shown, for values that say nothing to a reader.
    Name,
    /// The most frequent first.
    Count,
}

pub trait Presentation {
    fn column(&self, field: &str) -> ColumnStyle;

    fn value(&self, _scope: Scope, _field: &str, value: &[u8]) -> Value {
        Value::String(String::from_utf8_lossy(value).into_owned())
    }

    fn option_name(&self, field: &str, value: &[u8]) -> String {
        shown_text(self.value(Scope::Facet, field, value))
    }

    fn option_order(&self, _field: &str) -> OptionOrder {
        OptionOrder::Value
    }

    /// True when the rows without a field are an option of its facet.
    fn lists_unset(&self) -> bool {
        false
    }

    fn row_options(&self, _fields: &Fields) -> Value {
        json!({ "severity": "normal" })
    }
}

pub(crate) fn shown_text(value: Value) -> String {
    match value {
        Value::String(text) => text,
        other => other.to_string(),
    }
}
