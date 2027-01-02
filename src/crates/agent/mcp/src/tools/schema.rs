// SPDX-License-Identifier: GPL-3.0-or-later
//! The arguments of a call against the schema of the tool: a value of another type is converted when there is no
//! doubt what was meant, and is an error otherwise. A tool that read it as absent would answer another question.

use std::sync::OnceLock;

use nd_timegroup::TimeGrouping;
use serde_json::Value;

use crate::error::McpError;
use crate::params::{Params, whole};

/// The entry of `tools/list` for `name`.
pub(super) fn tool(name: &str) -> Option<&'static Value> {
    static LIST: OnceLock<Value> = OnceLock::new();
    LIST.get_or_init(super::list)
        .as_array()?
        .iter()
        .find(|tool| tool["name"] == name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Integer,
    Text,
    List,
    Object,
    /// A time: a number or a text, which its reader checks.
    Time,
}

impl Kind {
    fn of(schema: &Value) -> Option<Self> {
        match schema["type"].as_str() {
            Some("number" | "integer") => Some(Self::Integer),
            Some("string") => Some(Self::Text),
            Some("array") => Some(Self::List),
            Some("object") => Some(Self::Object),
            _ => schema["anyOf"].is_array().then_some(Self::Time),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Integer => "an integer",
            Self::Text => "a string",
            Self::List => "an array",
            Self::Object => "an object",
            Self::Time => "a number or a string",
        }
    }
}

fn type_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// A text that holds a JSON value of the kind that is wanted.
fn json(text: &str, wanted: fn(&Value) -> bool) -> Option<Value> {
    serde_json::from_str(text).ok().filter(wanted)
}

/// `value` as `schema` wants it; `None` when that cannot be told.
fn converted(schema: &Value, kind: Kind, value: Value) -> Option<Value> {
    Some(match (kind, value) {
        (Kind::Integer, Value::Number(n)) if n.is_i64() || n.is_u64() => Value::Number(n),
        (Kind::Integer, Value::Number(n)) => whole(n.as_f64()?)?.into(),
        (Kind::Integer, Value::String(text)) => whole(text.trim().parse().ok()?)?.into(),
        (Kind::Text, Value::String(text)) => Value::String(text),
        // several patterns, or words, of one text
        (Kind::Text, Value::Array(items)) => {
            let words: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
            Value::String(words?.join("|"))
        }
        // what the items are is for the reader of the list to say
        (Kind::List, Value::Array(items)) => Value::Array(items),
        (Kind::List, Value::String(text)) if text.trim_start().starts_with('[') => {
            converted(schema, kind, json(&text, Value::is_array)?)?
        }
        // one name of a list of names
        (Kind::List, Value::String(text)) if schema["items"]["type"] == "string" => {
            Value::Array(vec![Value::String(text)])
        }
        (Kind::Object, Value::Object(mut object)) => {
            // `labels`: each key has a list of values
            let each = &schema["additionalProperties"];
            if let Some(kind) = Kind::of(each) {
                for value in object.values_mut() {
                    *value = converted(each, kind, value.take())?;
                }
            }
            Value::Object(object)
        }
        (Kind::Object, Value::String(text)) => {
            converted(schema, kind, json(&text, Value::is_object)?)?
        }
        (Kind::Time, value @ (Value::Number(_) | Value::String(_))) => value,
        _ => return None,
    })
}

/// The values that are offered, where the reader of the parameter would take another one for the default.
fn check_choices(name: &str, schema: &Value, value: &Value) -> Result<(), McpError> {
    if !matches!(name, "method" | "group_by" | "status") {
        return Ok(());
    }
    let (choices, values) = match value {
        Value::Array(items) => (&schema["items"]["enum"], items.iter().collect()),
        one => (&schema["enum"], vec![one]),
    };
    let Some(choices) = choices.as_array() else {
        return Ok(());
    };
    // `group_by` may also have several names in one text
    let known = |value: &Value| match value.as_str() {
        Some(text) if name == "group_by" => text
            .split([',', '|'])
            .all(|word| choices.iter().any(|choice| choice == word.trim())),
        _ => choices.contains(value),
    };
    match values.into_iter().find(|value| !known(value)) {
        None => Ok(()),
        Some(value) => Err(McpError::invalid_params(format!(
            "Invalid value {value} for parameter '{name}'. Use one of: {}.",
            choices
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Converts `arguments` to the types of the schema of `tool`, and checks their limits.
pub(super) fn conform(tool: &Value, arguments: &mut Params) -> Result<(), McpError> {
    let Some(properties) = tool["inputSchema"]["properties"].as_object() else {
        return Ok(());
    };
    // C takes a condition only as a text, and a percentage also as the digits that a number has
    let condition = arguments
        .get("time_group")
        .and_then(Value::as_str)
        .and_then(TimeGrouping::from_name)
        .is_some_and(TimeGrouping::is_condition);
    for (name, schema) in properties {
        let (Some(kind), Some(value)) = (Kind::of(schema), arguments.get_mut(name)) else {
            continue;
        };
        // an empty text where no text is wanted says as little as `null`; as a time it asks for the default
        let empty = value.as_str() == Some("") && !matches!(kind, Kind::Text | Kind::Time);
        if value.is_null() || empty {
            *value = Value::Null;
            continue;
        }
        // the digits of a percentile, or of the time of a cursor
        if let Value::Number(n) = value
            && (name == "cursor" || name == "time_group_options" && !condition)
        {
            *value = Value::String(n.to_string());
        }
        // C takes these as one text only; their reader says what is wrong with a list, or a number for a condition
        let one_text = matches!(
            name.as_str(),
            "time_group" | "aggregation" | "time_group_options"
        );
        if one_text && (value.is_array() || condition && value.is_number()) {
            continue;
        }
        let sent = type_of(value);
        let Some(conforming) = converted(schema, kind, value.take()) else {
            let items = match schema["items"]["type"].as_str() {
                Some("string") => " of strings",
                Some("array") => " of arrays",
                _ => "",
            };
            return Err(McpError::invalid_params(format!(
                "The '{name}' parameter must be {}{items}, not {sent}.",
                kind.name()
            )));
        };
        *value = conforming;
        check_choices(name, schema, value)?;
        let number = value.as_i64();
        let below = schema["minimum"]
            .as_i64()
            .zip(number)
            .is_some_and(|(m, n)| n < m);
        let above = schema["maximum"]
            .as_i64()
            .zip(number)
            .is_some_and(|(m, n)| n > m);
        let long = schema["maxItems"]
            .as_u64()
            .zip(value.as_array())
            .is_some_and(|(m, a)| a.len() as u64 > m);
        // these have messages of their own, which say more
        let told = matches!(
            name.as_str(),
            "points" | "conditions" | "columns" | "timeout"
        );
        // the weights tools move their limit into their own range
        let clamped = name == "cardinality_limit"
            && tool["name"]
                .as_str()
                .is_some_and(|tool| tool.starts_with("find_"));
        if (below || above) && !told && !clamped {
            let limit = |key: &str| schema[key].as_i64();
            return Err(McpError::invalid_params(
                match (limit("minimum"), limit("maximum")) {
                    (Some(min), Some(max)) => format!("{name} must be between {min} and {max}"),
                    (Some(min), None) => format!("{name} must be at least {min}"),
                    _ => format!("{name} is out of range"),
                },
            ));
        }
        if long && !told {
            return Err(McpError::invalid_params(format!(
                "Too many values for '{name}'."
            )));
        }
    }
    Ok(())
}
