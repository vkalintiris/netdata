// SPDX-License-Identifier: GPL-3.0-or-later
//! The request as it was understood, which an answer repeats.

use crate::Direction;
use serde_json::{Value, json};

pub(super) struct EchoInput<'a> {
    pub(super) info: bool,
    pub(super) after_realtime_usec: Option<u64>,
    pub(super) before_realtime_usec: Option<u64>,
    pub(super) if_modified_since_usec: u64,
    pub(super) anchor: Option<u64>,
    pub(super) direction: Direction,
    pub(super) limit: usize,
    pub(super) slice: bool,
    pub(super) data_only: bool,
    pub(super) delta: bool,
    pub(super) tail: bool,
    pub(super) sampling: u64,
    pub(super) source_type: u64,
    pub(super) requested_facets: Option<&'a [String]>,
    pub(super) selections: Option<&'a Value>,
    pub(super) histogram: Option<&'a str>,
    pub(super) query: Option<&'a str>,
}

pub(super) fn echo_of(input: &EchoInput<'_>) -> Value {
    let mut out = json!({
        "info": input.info,
        "slice": input.slice,
        "data_only": input.data_only,
        "delta": input.delta,
        "tail": input.tail,
        "sampling": input.sampling,
        "source_type": input.source_type,
        "after": input.after_realtime_usec.unwrap_or(0) / 1_000_000,
        "before": input.before_realtime_usec.unwrap_or(0) / 1_000_000,
        "if_modified_since": input.if_modified_since_usec,
        "anchor": input.anchor.unwrap_or(0),
        "direction": match input.direction {
            Direction::Forward => "forward",
            Direction::Backward => "backward",
        },
        "last": input.limit,
        "query": input.query,
        "histogram": input.histogram,
    });
    if let Some(facets) = input.requested_facets
        && let Some(object) = out.as_object_mut()
    {
        object.insert(
            "facets".to_string(),
            facets
                .iter()
                .map(|field| Value::String(field.clone()))
                .collect(),
        );
    }
    if let Some(Value::Object(selections)) = input.selections
        && let Some(object) = out.as_object_mut()
    {
        let mut selections = selections.clone();
        if let Some(Value::Array(sources)) = selections.get_mut("__logs_sources") {
            sources.fill(Value::Null);
        }
        object.insert("selections".to_string(), Value::Object(selections));
    }
    out
}
