// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON-RPC 2.0: one message or a batch in, responses out. C: `mcp-jsonrpc.c`.

use serde_json::{Map, Value, json};

use crate::error::McpError;

/// The most requests of one batch.
pub(crate) const MAX_BATCH: usize = 64;
/// The most bytes of the responses of one message.
pub(crate) const MAX_RESPONSE: usize = 16 * 1024 * 1024;
/// The most values of one message: each takes many times the memory of its text once parsed.
pub(crate) const MAX_VALUES: usize = 20_000;

/// A request that passed the checks of the envelope.
pub(crate) struct Request<'a> {
    /// `None` for a notification: it runs, and nothing is answered.
    pub(crate) id: Option<&'a Value>,
    pub(crate) method: &'a str,
    pub(crate) params: Option<&'a Map<String, Value>>,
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
    pub(crate) list: Vec<String>,
    /// Whether they belong in an array.
    pub(crate) batch: bool,
}

impl Responses {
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

/// About how many values a text holds: what opens or separates them, outside strings.
pub(crate) fn values(text: &[u8]) -> usize {
    let (mut count, mut string, mut escaped) = (0, false, false);
    for byte in text {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if string => escaped = true,
            b'"' => string = !string,
            b'[' | b'{' | b',' | b':' if !string => count += 1,
            _ => {}
        }
    }
    count
}

/// A response to a request of the server, which asks none: there is nothing to say to it.
fn is_response(message: &Value) -> bool {
    message.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && message.get("method").is_none()
        && message.get("id").is_some()
        && (message.get("result").is_some() || message.get("error").is_some())
}

/// The first value of the text; what follows it is ignored, as in C.
pub(crate) fn parse(text: &[u8]) -> Result<Value, String> {
    if values(text) > MAX_VALUES {
        return Err(format!("the message has more than {MAX_VALUES} values"));
    }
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

/// What running a request gives.
pub(crate) enum Outcome<P> {
    Done(Result<Value, McpError>),
    /// Not there yet; its result goes to [`Work::complete`].
    Pending(P),
}

/// A message while its requests run, one after another. It stops at each result that has to be waited for.
pub(crate) struct Work {
    queue: std::vec::IntoIter<Value>,
    responses: Responses,
    size: usize,
    /// The budget of the batch is spent: what follows does not run.
    full: bool,
    budget: usize,
}

impl Work {
    pub fn new(message: Value) -> Self {
        Self::within(message, MAX_BATCH, MAX_RESPONSE)
    }

    fn within(message: Value, most: usize, budget: usize) -> Self {
        let (queue, batch, refused) = match message {
            Value::Array(list) if list.is_empty() => {
                (Vec::new(), false, Some("Invalid request".to_string()))
            }
            Value::Array(list) if list.len() > most => {
                let text = format!("Batch has {} requests, the limit is {most}", list.len());
                (Vec::new(), false, Some(text))
            }
            Value::Array(list) => (list, true, None),
            one => (vec![one], false, None),
        };
        let list = refused
            .map(|text| refusal(&Value::Null, -32600, &text))
            .into_iter()
            .collect();
        Self {
            queue: queue.into_iter(),
            responses: Responses { list, batch },
            size: 0,
            full: false,
            budget,
        }
    }

    /// Runs requests until one has to be waited for, and returns it with its id. `None` when all ran.
    pub fn step<P>(
        &mut self,
        run: &mut dyn FnMut(&Request<'_>) -> Outcome<P>,
    ) -> Option<(Option<Value>, P)> {
        while let Some(message) = self.queue.next() {
            if is_response(&message) {
                continue;
            }
            let request = match envelope(&message) {
                // a refusal of the envelope is the same whether there is room or not
                Err(refused) => {
                    self.push(None, refused);
                    continue;
                }
                Ok(request) => request,
            };
            let id = request.id.cloned();
            if self.full {
                if let Some(id) = &id {
                    self.responses.list.push(too_large(id));
                }
                continue;
            }
            match run(&request) {
                Outcome::Done(result) => self.complete(id, result),
                Outcome::Pending(pending) => return Some((id, pending)),
            }
        }
        None
    }

    /// Takes the result of a request; that of a notification is dropped.
    pub fn complete(&mut self, id: Option<Value>, result: Result<Value, McpError>) {
        let Some(id) = id else {
            return;
        };
        let text = match result {
            Ok(result) => response(&id, "result", result),
            Err(error) => response(&id, "error", error.to_json()),
        };
        let text = if text.len() > MAX_RESPONSE {
            refusal(&id, -32001, "Response too large for transport")
        } else {
            text
        };
        self.push(Some(&id), text);
    }

    fn push(&mut self, id: Option<&Value>, text: String) {
        if self.responses.batch && (self.full || self.size + text.len() > self.budget) {
            self.full = true;
            self.responses.list.push(id.map_or(text, too_large));
            return;
        }
        self.size += text.len();
        self.full = self.size >= self.budget;
        self.responses.list.push(text);
    }

    pub fn done(&self) -> bool {
        self.queue.len() == 0
    }

    pub fn finish(self) -> Responses {
        self.responses
    }
}

fn too_large(id: &Value) -> String {
    refusal(id, -32001, "Batch response too large")
}

/// Answers a message of which nothing has to be waited for.
#[cfg(test)]
fn answer_within(
    message: &Value,
    most: usize,
    budget: usize,
    run: &mut dyn FnMut(&Request<'_>) -> Result<Value, McpError>,
) -> Responses {
    let mut work = Work::within(message.clone(), most, budget);
    let none = work.step::<std::convert::Infallible>(&mut |request| Outcome::Done(run(request)));
    assert!(none.is_none());
    work.finish()
}

#[cfg(test)]
mod tests;
