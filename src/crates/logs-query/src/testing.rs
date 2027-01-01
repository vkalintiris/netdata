// SPDX-License-Identifier: GPL-3.0-or-later
//! A Function for the tests.

use crate::presentation::{ColumnStyle, Presentation, Scope};
use crate::{ALL_SOURCES, LogsFunction};
use serde_json::Value;

pub(crate) fn function() -> LogsFunction {
    LogsFunction {
        help: "Logs of a test.".to_string(),
        source_selector_name: "Sources".to_string(),
        source_selector_help: "Select the sources".to_string(),
        source_noun: ("source", "sources"),
        source_groups: &[("all", ALL_SOURCES)],
        default_facets: vec!["PRIORITY".to_string()],
        default_columns: vec!["MESSAGE".to_string()],
        default_histogram: Some("PRIORITY".to_string()),
        has_slice: true,
        filter_value: |_, value| value.as_bytes().to_vec(),
        check_field: |_| Ok(()),
        unreadable: "Nothing can be read.",
    }
}

/// Shows the levels of syslog by name.
pub(crate) struct Levels;

impl Presentation for Levels {
    fn column(&self, _field: &str) -> ColumnStyle {
        ColumnStyle::default()
    }

    fn value(&self, _scope: Scope, _field: &str, value: &[u8]) -> Value {
        Value::from(match value {
            b"3" => "error".into(),
            b"6" => "info".into(),
            _ => String::from_utf8_lossy(value),
        })
    }
}
