// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON-RPC 2.0: one message or a batch in, responses out. C: `mcp-jsonrpc.c`.

use serde_json::{Map, Value, json};

use crate::error::McpError;

/// The most requests of one batch.
pub(crate) const MAX_BATCH: usize = 64;
/// The most bytes of the responses of one message.
pub(crate) const MAX_RESPONSE: usize = 16 * 1024 * 1024;

/// A request that passed the checks of the envelope.
pub(crate) struct Request<'a> {
    /// `None` for a notification: it runs, and nothing is answered.
    pub id: Option<&'a Value>,
    pub method: &'a str,
    pub params: Option<&'a Map<String, Value>>,
}

impl Request<'_> {
    pub fn params(&self) -> Map<String, Value> {
        self.params.cloned().unwrap_or_default()
    }
}

/// The answer to one message.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Responses {
    /// Empty when there were only notifications.
    pub list: Vec<String>,
    /// Whether they belong in an array.
    pub batch: bool,
}

impl Responses {
    fn one(response: String) -> Self {
        Self {
            list: vec![response],
            batch: false,
        }
    }

    /// The message as it is sent; `None` when nothing is.
    pub fn text(mut self) -> Option<String> {
        if self.batch && !self.list.is_empty() {
            Some(format!("[{}]", self.list.join(",")))
        } else {
            self.list.pop()
        }
    }
}

fn response(id: &Value, member: &str, value: Value) -> String {
    let mut response = Map::new();
    response.insert("jsonrpc".into(), "2.0".into());
    response.insert("id".into(), id.clone());
    response.insert(member.into(), value);
    Value::Object(response).to_string()
}

/// An error that is not the result of a method: it has no `data`.
pub(crate) fn refusal(id: &Value, code: i32, message: &str) -> String {
    response(id, "error", json!({"code": code, "message": message}))
}

/// The first value of the text; what follows it is ignored, as in C.
pub(crate) fn parse(text: &[u8]) -> Result<Value, String> {
    match serde_json::Deserializer::from_slice(text)
        .into_iter::<Value>()
        .next()
    {
        Some(Ok(value)) => Ok(value),
        Some(Err(error)) => Err(error.to_string()),
        None => Err("unexpected end of data".into()),
    }
}

fn envelope(message: &Value) -> Result<Request<'_>, String> {
    let null = Value::Null;
    let Some(request) = message.as_object() else {
        return Err(refusal(&null, -32600, "Invalid request"));
    };
    let id = request.get("id");
    if id.is_some_and(|id| !(id.is_null() || id.is_string() || id.is_number())) {
        return Err(refusal(&null, -32600, "Invalid id"));
    }
    let refuse = |code, message| Err(refusal(id.unwrap_or(&null), code, message));
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return refuse(-32600, "Invalid or missing jsonrpc version");
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return refuse(-32600, "Missing or invalid method");
    };
    let params = match request.get("params") {
        None => None,
        Some(Value::Object(params)) => Some(params),
        Some(_) => return refuse(-32602, "Params must be an object"),
    };
    Ok(Request { id, method, params })
}

/// Runs one request. `None` for a notification.
fn single(
    message: &Value,
    run: &mut dyn FnMut(&Request<'_>) -> Result<Value, McpError>,
) -> Option<String> {
    let request = match envelope(message) {
        Ok(request) => request,
        Err(refused) => return Some(refused),
    };
    let outcome = run(&request);
    let id = request.id?;
    let text = match outcome {
        Ok(result) => response(id, "result", result),
        Err(error) => response(id, "error", error.to_json()),
    };
    if text.len() > MAX_RESPONSE {
        return Some(refusal(id, -32001, "Response too large for transport"));
    }
    Some(text)
}

/// Answers a parsed message.
pub(crate) fn answer(
    message: &Value,
    run: &mut dyn FnMut(&Request<'_>) -> Result<Value, McpError>,
) -> Responses {
    answer_within(message, MAX_BATCH, MAX_RESPONSE, run)
}

fn answer_within(
    message: &Value,
    most: usize,
    budget: usize,
    run: &mut dyn FnMut(&Request<'_>) -> Result<Value, McpError>,
) -> Responses {
    let Value::Array(batch) = message else {
        return Responses {
            list: single(message, run).into_iter().collect(),
            batch: false,
        };
    };
    if batch.is_empty() {
        return Responses::one(refusal(&Value::Null, -32600, "Invalid request"));
    }
    if batch.len() > most {
        let text = format!("Batch has {} requests, the limit is {most}", batch.len());
        return Responses::one(refusal(&Value::Null, -32600, &text));
    }

    let (mut list, mut size, mut full) = (Vec::new(), 0, false);
    for message in batch {
        let refused = || match envelope(message) {
            // not run, or its response does not fit
            Ok(request) => request
                .id
                .map(|id| refusal(id, -32001, "Batch response too large")),
            Err(refused) => Some(refused),
        };
        let next = if full {
            refused()
        } else {
            match single(message, run) {
                Some(response) if size + response.len() > budget => {
                    full = true;
                    refused()
                }
                response => {
                    size += response.as_ref().map_or(0, String::len);
                    full = size >= budget;
                    response
                }
            }
        };
        list.extend(next);
    }
    Responses { list, batch: true }
}

#[cfg(test)]
mod tests;
