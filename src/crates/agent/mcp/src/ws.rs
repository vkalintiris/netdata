// SPDX-License-Identifier: GPL-3.0-or-later
//! MCP over WebSocket: a message a frame. The requests of a connection are worked on one after another on a thread
//! of its own, so that a cancellation is read while a request runs.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use nd_http::{Message, Request, Sender, Session};
use serde_json::Value;

use crate::{Client, Hooks, Server, rpc};

/// The messages that may wait for the one being worked on.
const QUEUE: usize = 32;

/// What the thread of a connection shares with the reader of its frames.
#[derive(Default)]
struct Shared {
    closed: AtomicBool,
    /// The requests that wait or run, by the text of their id; `true` once cancelled.
    requests: Mutex<HashMap<String, bool>>,
}

impl Shared {
    fn requests(&self) -> MutexGuard<'_, HashMap<String, bool>> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cancelled(&self, id: Option<&Value>) -> bool {
        self.closed.load(Relaxed)
            || id.is_some_and(|id| self.requests().get(&id.to_string()) == Some(&true))
    }
}

pub(crate) struct Connection {
    server: Arc<Server>,
    client: Client,
    shared: Arc<Shared>,
    queue: Option<SyncSender<Value>>,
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

fn reply(ws: &Sender, text: String) {
    ws.send(Message::Text(text));
}

/// Says one text to the client.
type Say<'a> = &'a dyn Fn(String);

impl Connection {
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
}

impl Connection {
    fn new(server: Arc<Server>, client: Client) -> Self {
        Self {
            server,
            client,
            shared: Arc::default(),
            queue: None,
        }
    }

    /// Starts the thread that works on the requests.
    fn start(&mut self, say: impl Fn(String) + Send + Sync + 'static) {
        let (queue, work) = sync_channel::<Value>(QUEUE);
        let (server, client) = (self.server.clone(), self.client.clone());
        let shared = self.shared.clone();
        let thread = std::thread::Builder::new()
            .name("mcp-ws".into())
            .spawn(move || {
                for message in work {
                    if shared.closed.load(Relaxed) {
                        break;
                    }
                    let cancelled = |id: Option<&Value>| shared.cancelled(id);
                    let hooks = Hooks {
                        cancelled: &cancelled,
                        notify: &say,
                    };
                    let answer = server.parsed(&client, &message, &hooks);
                    // the answer to a request that was cancelled is not sent
                    let dropped = !answer.batch && shared.cancelled(message.get("id"));
                    for id in ids(&message) {
                        shared.requests().remove(&id.to_string());
                    }
                    if let Some(text) = answer.text().filter(|_| !dropped) {
                        say(text);
                    }
                }
            });
        self.queue = thread.is_ok().then_some(queue);
    }

    /// Takes a text frame.
    fn take(&mut self, text: &str, say: Say<'_>) {
        // the bare `ping` of some clients means nothing
        if text.trim().eq_ignore_ascii_case("ping") {
            return;
        }
        let Ok(message) = rpc::parse(text.as_bytes()) else {
            return say(rpc::refusal(&Value::Null, -32700, "Parse error"));
        };
        if self.cancel(&message) {
            return;
        }
        let waiting: Vec<Value> = ids(&message).cloned().collect();
        self.shared
            .requests()
            .extend(waiting.iter().map(|id| (id.to_string(), false)));
        let sent = self
            .queue
            .as_ref()
            .is_some_and(|queue| queue.try_send(message).is_ok());
        if !sent {
            for id in &waiting {
                self.shared.requests().remove(&id.to_string());
                say(rpc::refusal(id, -32000, "Too many requests are waiting"));
            }
        }
    }
}

impl Session for Connection {
    fn on_connect(&mut self, ws: &Sender) {
        let ws = ws.clone();
        self.start(move |text| reply(&ws, text));
    }

    fn on_message(&mut self, ws: &Sender, message: Message) {
        // binary frames mean nothing
        if let Message::Text(text) = message {
            self.take(&text, &|answer| reply(ws, answer));
        }
    }

    fn on_close(&mut self, _ws: &Sender, _reason: &str) {
        self.shared.closed.store(true, Relaxed);
    }

    fn on_disconnect(&mut self) {
        self.shared.closed.store(true, Relaxed);
        self.queue = None;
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
    pub fn websocket(self: &Arc<Self>, req: &Request) -> Box<dyn Session> {
        let host = self.deps.data.agents.localhost();
        let client = self.client(host, req, req.auth.clone());
        Box::new(Connection::new(self.clone(), client))
    }
}

#[cfg(test)]
mod tests;
