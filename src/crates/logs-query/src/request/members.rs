// SPDX-License-Identifier: GPL-3.0-or-later
//! The members of a request, with the types that they must have.

use serde_json::{Map, Value};

/// Checks the members of a request and converts numbers and booleans that came as text. A member of
/// a wrong type is an error, because ignoring it would answer another question than the one asked.
pub(super) fn typed_request_members(
    object: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut members = object.clone();
    for (key, value) in &mut members {
        let converted = match key.as_str() {
            "info" | "delta" | "tail" | "slice" | "data_only" => boolean_member(value),
            "after" | "before" => integer_member::<i64>(value),
            "sampling" | "if_modified_since" | "anchor" | "last" => integer_member::<u64>(value),
            "direction" | "query" | "histogram" => text_member(value),
            "facets" => {
                require_strings(value, "member 'facets'", "facets array")?;
                continue;
            }
            "selections" => {
                let selections = value
                    .as_object()
                    .ok_or("member 'selections' is not an object")?;
                for (field, values) in selections.iter().filter(|(field, _)| *field != "query") {
                    let name = format!("selection '{field}'");
                    require_strings(values, &name, &format!("{name} array"))?;
                }
                continue;
            }
            _ => continue,
        };
        *value = converted.ok_or_else(|| format!("invalid value {value} for '{key}'"))?;
    }
    Ok(members)
}

fn require_strings(value: &Value, name: &str, array: &str) -> Result<(), String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{name} is not an array"))?;
    match items.iter().position(|item| !item.is_string()) {
        Some(index) => Err(format!("{array} item {index} is not a string")),
        None => Ok(()),
    }
}

fn boolean_member(value: &Value) -> Option<Value> {
    let value = match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64()? != 0.0,
        Value::String(value) => match value.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" => true,
            "false" | "no" | "off" => false,
            _ => return None,
        },
        _ => return None,
    };
    Some(Value::from(value))
}

fn integer_member<T>(value: &Value) -> Option<Value>
where
    T: TryFrom<i128> + Into<Value>,
{
    let value = match value {
        Value::Null => 0,
        Value::Bool(value) => i128::from(*value),
        Value::Number(value) => match (value.as_i64(), value.as_u64(), value.as_f64()) {
            (Some(value), _, _) => i128::from(value),
            (_, Some(value), _) => i128::from(value),
            (_, _, value) => value? as i128,
        },
        Value::String(value) => value.trim_start().parse().ok()?,
        _ => return None,
    };
    T::try_from(value).ok().map(Into::into)
}

fn text_member(value: &Value) -> Option<Value> {
    match value {
        Value::Null => Some(Value::from("")),
        Value::String(_) => Some(value.clone()),
        Value::Bool(_) | Value::Number(_) => Some(Value::from(value.to_string())),
        _ => None,
    }
}

pub(super) fn get_bool(object: &Map<String, Value>, key: &str) -> Option<bool> {
    object.get(key).and_then(Value::as_bool)
}

pub(super) fn get_i64(object: &Map<String, Value>, key: &str) -> Option<i64> {
    object.get(key).and_then(Value::as_i64)
}

pub(super) fn get_u64(object: &Map<String, Value>, key: &str) -> Option<u64> {
    object.get(key).and_then(Value::as_u64)
}

pub(super) fn get_str<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

/// The texts of an array; `None` when it is not one.
pub(crate) fn string_array(value: Option<&Value>) -> Option<Vec<String>> {
    let Value::Array(items) = value? else {
        return None;
    };
    Some(
        items
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
    )
}
