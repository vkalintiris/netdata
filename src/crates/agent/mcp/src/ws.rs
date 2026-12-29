// SPDX-License-Identifier: GPL-3.0-or-later
//! MCP over WebSocket: a message a frame. Its requests run on the thread that read it, one of those for heavy
//! requests; what has to wait for a function goes on as a task, and the frames that follow are read meanwhile.
//! With enough of those waiting the connection takes no more, and the client is not read until one ends. Its
//! cancellations wait with the rest; that it left is noticed all the same.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use nd_http::{Message, Request, Sender, Session};
use serde_json::Value;

use crate::{Client, Hooks, Server, rpc};

/// The messages of a connection that may wait for functions at once, and the bytes of their text: beyond either,
/// no more are taken.
const MOST_WAITING: usize = 8;
const MOST_WAITING_BYTES: usize = nd_http::MAX_REQUEST_SIZE;

/// What the tasks of a connection share with the reader of its frames.
#[derive(Default)]
struct Shared {
    closed: AtomicBool,
    /// Whether the client has left or the server stops, which no frame says while the client is not read.
    left: OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
    /// The messages that wait for functions, and the bytes of their text.
    waiting: AtomicUsize,
    bytes: AtomicUsize,
    /// The requests that wait or run, by the text of their id; `true` once cancelled.
    requests: Mutex<HashMap<String, bool>>,
}

impl Shared {
    fn requests(&self) -> MutexGuard<'_, HashMap<String, bool>> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cancelled(&self, id: Option<&Value>) -> bool {
        self.closed.load(Relaxed)
            || self.left.get().is_some_and(|left| left())
            || id.is_some_and(|id| self.requests().get(&id.to_string()) == Some(&true))
    }
}

pub(crate) struct Connection {
    server: Server,
    client: Client,
    shared: Arc<Shared>,
}

fn messages(message: &Value) -> &[Value] {
    match message {
        Value::Array(batch) => batch,
        one => std::slice::from_ref(one),
    }
}

/// The ids that the answer will name.
fn ids(message: &Value) -> impl Iterator<Item = &Value> {
    messages(message)
        .iter()
        .filter_map(|m| m.get("method").and(m.get("id")))
}

/// Says one text to the client; without one, only that the connection may take messages again.
type Say = Arc<dyn Fn(Option<String>) + Send + Sync>;

impl Shared {
    /// Sends what a message was answered, and forgets its requests.
    fn answered(&self, message_ids: &[Value], responses: rpc::Responses, say: &Say) {
        // the answer to a request that was cancelled is not sent
        let dropped = !responses.batch && self.cancelled(message_ids.first());
        for id in message_ids {
            self.requests().remove(&id.to_string());
        }
        if let Some(text) = responses.text().filter(|_| !dropped) {
            say(Some(text));
        }
    }
}

impl Connection {
    fn new(server: Server, client: Client) -> Self {
        Self {
            server,
            client,
            shared: Arc::default(),
        }
    }

    /// Whether the message only cancels requests; if so, they are marked.
    fn cancel(&self, message: &Value) -> bool {
        let is_cancel =
            |m: &Value| m.get("method").and_then(Value::as_str) == Some("notifications/cancelled");
        for m in messages(message).iter().filter(|m| is_cancel(m)) {
            if let Some(id) = m.pointer("/params/requestId")
                && let Some(cancelled) = self.shared.requests().get_mut(&id.to_string())
            {
                *cancelled = true;
            }
        }
        matches!(message, Value::Object(_)) && is_cancel(message)
    }

    /// Takes a text frame.
    fn take(&mut self, text: &str, say: &Say) {
        // the bare `ping` of some clients means nothing
        if text.trim().eq_ignore_ascii_case("ping") {
            return;
        }
        let Ok(message) = rpc::parse(text.as_bytes()) else {
            return say(Some(rpc::refusal(&Value::Null, -32700, "Parse error")));
        };
        if self.cancel(&message) {
            return;
        }
        let ids: Vec<Value> = ids(&message).cloned().collect();
        self.shared
            .requests()
            .extend(ids.iter().map(|id| (id.to_string(), false)));
        let shared = self.shared.clone();
        let notify = say.clone();
        let hooks = Hooks {
            cancelled: Arc::new(move |id| shared.cancelled(id)),
            notify: Arc::new(move |text| notify(Some(text))),
        };
        let mut work = rpc::Work::new(message);
        let Some(first) = self.server.begin(&self.client, &mut work, &hooks) else {
            return self.shared.answered(&ids, work.finish(), say);
        };
        let bytes = text.len();
        self.shared.waiting.fetch_add(1, Relaxed);
        self.shared.bytes.fetch_add(bytes, Relaxed);
        let runtime = self.server.deps.functions.runtime.clone();
        let rest = self
            .server
            .clone()
            .end(self.client.clone(), work, first, hooks);
        let (shared, say) = (self.shared.clone(), say.clone());
        runtime.spawn(async move {
            if let Some(responses) = rest.await {
                shared.answered(&ids, responses, &say);
            }
            shared.waiting.fetch_sub(1, Relaxed);
            shared.bytes.fetch_sub(bytes, Relaxed);
            say(None);
        });
    }
}

impl Session for Connection {
    fn full(&self) -> bool {
        self.shared.waiting.load(Relaxed) >= MOST_WAITING
            || self.shared.bytes.load(Relaxed) >= MOST_WAITING_BYTES
    }

    fn on_message(&mut self, ws: &Sender, message: Message) {
        // binary frames mean nothing
        if let Message::Text(text) = message {
            let ws = ws.clone();
            let say: Say = Arc::new(move |answer| match answer {
                Some(text) => {
                    ws.send(Message::Text(text));
                }
                None => ws.wake(),
            });
            self.take(&text, &say);
        }
    }

    fn on_close(&mut self, _ws: &Sender, _reason: &str) {
        self.shared.closed.store(true, Relaxed);
    }

    fn on_disconnect(&mut self) {
        self.shared.closed.store(true, Relaxed);
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shared.closed.store(true, Relaxed);
    }
}

impl Server {
    /// The session of a connection that speaks MCP. The web server has already checked the access lists, and
    /// given the sender of a preview key its rights.
    pub fn websocket(&self, req: &Request) -> Box<dyn Session> {
        let host = self.deps.data.agents.localhost();
        let client = self.client(host, req, req.auth.clone());
        let connection = Connection::new(self.clone(), client);
        // a copy of the request holds neither the connection nor its memory
        let request = req.clone();
        let _ = connection
            .shared
            .left
            .set(Box::new(move || request.cancelled()));
        Box::new(connection)
    }
}

#[cfg(test)]
mod tests;
