// SPDX-License-Identifier: GPL-3.0-or-later
//! What differs between the Functions that show logs.

/// A Function that shows logs.
#[derive(Debug, Clone)]
pub struct LogsFunction {
    pub help: String,
    pub source_selector_name: String,
    pub source_selector_help: String,
    /// The word for one source and for more.
    pub source_noun: (&'static str, &'static str),
    /// The groups that sources can be selected by, and their bits. The one with
    /// [`crate::ALL_SOURCES`] has all.
    pub source_groups: &'static [(&'static str, u64)],
    pub default_facets: Vec<String>,
    /// The columns that every table has, in their order.
    pub default_columns: Vec<String>,
    pub default_histogram: Option<String>,
    /// True when the function can answer from indexes, which the parameter `slice` is about.
    pub has_slice: bool,
    /// The value to look for when a user selects one: the text shown may stand for another.
    pub filter_value: fn(field: &str, value: &str) -> Vec<u8>,
    /// Says what is wrong with the name of a field that cannot exist.
    pub check_field: fn(name: &[u8]) -> Result<(), String>,
    /// The error when no source could be read.
    pub unreadable: &'static str,
}
