// SPDX-License-Identifier: GPL-3.0-or-later
//! The filters that the store applies itself.
//!
//! The table of its keys is fixed: to try at each query which ones work would cost more than it saves. The rows are
//! checked again in any case, so a key that lets too much through does no harm. One that leaves out too much would hide
//! rows: `macos/tests.rs` compares each key with a reading without it.

use logs_query::{Filter, MAX_VALUE_LENGTH, UNSET_VALUE};

use crate::{columns::Column, row::level_name};

/// A filter with more values is left to us: the system parses the predicate by recursion.
const MOST_VALUES: usize = 100;

/// A key of the store that must have one of these values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Condition {
    pub key: &'static str,
    pub values: Vec<KeyValue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyValue {
    Text(String),
    Number(i64),
}

/// What the store can do of the filters. An entry that they select meets all the conditions.
pub fn conditions(filters: &[Filter]) -> Vec<Condition> {
    filters.iter().filter_map(condition).collect()
}

/// A column, its key in the store, and the value there.
type Key = (Column, &'static str, fn(&str) -> Option<KeyValue>);

const KEYS: [Key; 7] = [
    (Column::Subsystem, "subsystem", text),
    (Column::Category, "category", text),
    (Column::Process, "process", text),
    (Column::Sender, "sender", text),
    (Column::SignpostName, "signpostName", text),
    (Column::Pid, "processIdentifier", pid),
    (Column::Level, "logType", log_type),
];

fn condition(filter: &Filter) -> Option<Condition> {
    let of_field = |(column, ..): &&Key| column.name().as_bytes() == filter.field;
    let (_, key, to_store) = KEYS.iter().find(of_field)?;
    let count = filter.values.len();
    if count == 0 || count > MOST_VALUES {
        return None;
    }
    // One value that the store cannot look for leaves the whole filter to us.
    let value = |value: &Vec<u8>| {
        // a longer one is cut in the row, and "-" stands for entries without the field
        let is_exact = value.len() < MAX_VALUE_LENGTH && value != UNSET_VALUE;
        str::from_utf8(value)
            .ok()
            .filter(|_| is_exact)
            .and_then(to_store)
    };
    let values = filter.values.iter().map(value).collect::<Option<_>>()?;
    Some(Condition { key, values })
}

fn text(value: &str) -> Option<KeyValue> {
    Some(KeyValue::Text(value.to_owned()))
}

fn pid(value: &str) -> Option<KeyValue> {
    let pid: i32 = value.parse().ok()?;
    // "+1" and "01" are numbers too, but no row has them
    (pid.to_string() == value).then_some(KeyValue::Number(pid.into()))
}

/// The store has names of its own for the levels. It has none for an entry without one.
fn log_type(value: &str) -> Option<KeyValue> {
    let names = ["debug", "info", "default", "error", "fault"];
    let (_, name) = (1..)
        .map(level_name)
        .zip(names)
        .find(|(shown, _)| *shown == value)?;
    Some(KeyValue::Text(name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(field: &str, values: &[&str]) -> Option<(&'static str, Vec<KeyValue>)> {
        let found = conditions(&[Filter::new(field, values.iter().copied())]);
        found.into_iter().next().map(|one| (one.key, one.values))
    }

    #[test]
    fn the_store_gets_the_filters_that_it_knows() {
        let text = |text: &str| KeyValue::Text(text.into());
        for (field, value, key, expected) in [
            ("SUBSYSTEM", "com.x", "subsystem", text("com.x")),
            ("CATEGORY", "net", "category", text("net")),
            ("PROCESS", "a' OR 1=1", "process", text("a' OR 1=1")),
            ("SENDER", "libxpc", "sender", text("libxpc")),
            ("PID", "42", "processIdentifier", KeyValue::Number(42)),
            ("LEVEL", "Notice", "logType", text("default")),
            ("LEVEL", "Fault", "logType", text("fault")),
            ("SIGNPOST_NAME", "load", "signpostName", text("load")),
        ] {
            assert_eq!(of(field, &[value]), Some((key, vec![expected])), "{field}");
        }
        let (_, values) = of("LEVEL", &["Error", "Debug"]).unwrap();
        assert_eq!(values, [text("error"), text("debug")]);
    }

    #[test]
    fn what_the_store_cannot_look_for_is_left_to_us() {
        let long = "x".repeat(MAX_VALUE_LENGTH);
        let many: Vec<String> = (0..=MOST_VALUES).map(|one| one.to_string()).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        for (field, values) in [
            ("STORE_CATEGORY", &["Undefined"][..]),
            ("ENTRY_TYPE", &["Log"]),
            ("MESSAGE", &["x"]),
            ("NOTHING", &["x"]),
            ("PROCESS", &[]),
            ("PROCESS", &["launchd", "-"]),
            ("PROCESS", &[&long]),
            ("PROCESS", &many),
            ("PID", &["x"]),
            ("PID", &["01"]),
            ("LEVEL", &["Error", "Undefined"]),
            ("LEVEL", &["error"]),
            ("SIGNPOST_TYPE", &["Event"]),
        ] {
            assert_eq!(of(field, values), None, "{field}");
        }
    }
}
