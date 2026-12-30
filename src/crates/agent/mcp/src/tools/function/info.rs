// SPDX-License-Identifier: GPL-3.0-or-later
//! What a function says about itself when it is asked `<function> info`, kept for some minutes.
//! C: `mcp-tools-execute-function-registry.c`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use uuid::Uuid;

/// The longest name of a function that is looked up.
pub(super) const MAX_NAME: usize = 250;
/// How long an answer is believed.
const TTL: Duration = Duration::from_secs(600);
/// The names are the text of callers, so what is kept of them has a limit.
const MAX_ENTRIES: usize = 1000;

#[derive(Clone, Debug, Default)]
pub(super) struct Choice {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) info: String,
}

/// A parameter without which the function does not answer.
#[derive(Clone, Debug, Default)]
pub(super) struct Required {
    pub(crate) id: String,
    pub(crate) help: String,
    /// Any number of choices, not exactly one.
    pub(crate) many: bool,
    pub(crate) choices: Vec<Choice>,
}

/// Where the next page of a log starts.
#[derive(Clone, Debug, Default)]
pub(super) struct Pagination {
    pub(crate) enabled: bool,
    pub(crate) key: String,
    pub(crate) column: String,
    /// The column holds microseconds, the only unit there is.
    pub(crate) usec: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Info {
    /// Parameters go in a payload, not in the command.
    pub(crate) post: bool,
    pub(crate) history: bool,
    pub(crate) timeframe: bool,
    pub(crate) last: bool,
    pub(crate) data_only: bool,
    pub(crate) direction: bool,
    pub(crate) query: bool,
    pub(crate) slice: bool,
    pub(crate) pagination: Pagination,
    pub(crate) required: Vec<Required>,
}

fn word(object: &Value, name: &str) -> String {
    match object.get(name) {
        Some(Value::String(text)) => text.clone(),
        None | Some(Value::Null) => String::new(),
        Some(other) => other.to_string(),
    }
}

fn flag(object: &Value, name: &str) -> bool {
    object.get(name).and_then(Value::as_bool).unwrap_or(false)
}

fn list<'a>(object: &'a Value, name: &str) -> &'a [Value] {
    object
        .get(name)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

impl Info {
    pub fn parse(answer: &Value) -> Self {
        let accepted = |name: &str| {
            list(answer, "accepted_params")
                .iter()
                .any(|p| p.as_str() == Some(name))
        };
        let pagination = answer
            .get("pagination")
            .filter(|p| flag(p, "enabled"))
            .map(|p| {
                let units = p.get("units").and_then(Value::as_str);
                Pagination {
                    enabled: units.is_none_or(|u| u == "timestamp_usec"),
                    key: word(p, "key"),
                    column: word(p, "column"),
                    usec: units == Some("timestamp_usec"),
                }
            })
            .unwrap_or_default();
        let required = list(answer, "required_params")
            .iter()
            .map(|param| Required {
                id: word(param, "id"),
                help: word(param, "help"),
                many: param.get("type").and_then(Value::as_str) == Some("multiselect"),
                choices: list(param, "options")
                    .iter()
                    .map(|option| Choice {
                        id: word(option, "id"),
                        name: word(option, "name"),
                        info: word(option, "info"),
                    })
                    .collect(),
            })
            .collect();
        Self {
            post: answer.get("v").and_then(Value::as_i64).unwrap_or(1) >= 3,
            history: flag(answer, "has_history"),
            timeframe: accepted("after") || accepted("before"),
            last: accepted("last"),
            data_only: accepted("data_only"),
            direction: accepted("direction"),
            query: accepted("query"),
            slice: accepted("slice"),
            pagination,
            required,
        }
    }
}

/// The node, the access of the caller and the name: what a function says may depend on who asks, so what one
/// caller was told is never shown to another with other rights.
pub(super) type Key = (Uuid, u32, String);

#[derive(Default)]
pub(crate) struct InfoCache {
    entries: Mutex<HashMap<Key, (Instant, Arc<Info>)>>,
}

impl InfoCache {
    fn entries(&self) -> MutexGuard<'_, HashMap<Key, (Instant, Arc<Info>)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What was answered lately.
    pub(super) fn fresh(&self, key: &Key) -> Option<Arc<Info>> {
        self.entries()
            .get(key)
            .filter(|(at, _)| at.elapsed() < TTL)
            .map(|(_, info)| info.clone())
    }

    /// Keeps a new answer. When there is none, an old one is used.
    pub(super) fn store<E>(&self, key: Key, asked: Result<Info, E>) -> Result<Arc<Info>, E> {
        let mut entries = self.entries();
        match asked {
            Ok(info) => {
                let info = Arc::new(info);
                if entries.len() >= MAX_ENTRIES {
                    entries.retain(|_, (at, _)| at.elapsed() < TTL);
                    if entries.len() >= MAX_ENTRIES {
                        entries.clear();
                    }
                }
                entries.insert(key, (Instant::now(), info.clone()));
                Ok(info)
            }
            Err(error) => entries.get(&key).map(|(_, info)| info.clone()).ok_or(error),
        }
    }
}
