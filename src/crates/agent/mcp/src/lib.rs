// SPDX-License-Identifier: GPL-3.0-or-later
//! The server of the Model Context Protocol: AI clients ask it for metrics, alerts, functions and logs. C: `web/mcp`.
//!
//! The server takes one JSON-RPC message with the rights of its sender and gives the answer. The
//! transports are around it: `/mcp` and `/sse` as [`nd_api::Mcp`], and WebSocket as [`Server::websocket`].
//!
//! The web server must give the sender of a [`PreviewKey`] that verifies its rights (`nd_http::Bearer`).
//!
//! This crate turns on the feature `preserve_order` of `serde_json` for the whole build: keys of objects are not
//! sorted.

#![forbid(unsafe_code)]

mod alerts;
mod error;
mod http;
mod key;
mod methods;
mod params;
mod rpc;
mod tools;
mod ws;

#[cfg(test)]
mod tests;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nd_api::endpoints::AgentView;
use nd_api::endpoints::FunctionCalls;
use nd_api::selection::QueryData;
use nd_api::{Caller, Control, Host, QueryCounter};
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, Room, Transport};
use serde_json::Value;
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::error::McpError;

pub use alerts::{Alerts, AlertsQuestion, TransitionsQuestion};
pub use key::PreviewKey;

/// What the server needs of the daemon.
pub struct Deps {
    /// Who answers queries of data and of weights.
    pub data: Arc<QueryData>,
    /// Who answers what describes nodes and contexts.
    pub view: Arc<AgentView>,
    /// Who runs functions.
    pub functions: FunctionCalls,
    pub alerts: Arc<dyn Alerts>,
    /// What `initialize` says the version is.
    pub version: String,
    /// `None` when there is no key that opens everything.
    pub preview_key: Option<Arc<PreviewKey>>,
    /// Whether the agent wants bearer tokens.
    pub bearer_protected: Box<dyn Fn() -> bool + Send + Sync>,
    /// Who counts what the queries cost.
    pub counter: Option<Arc<dyn QueryCounter>>,
}

/// Who sends a message.
#[derive(Clone)]
pub(crate) struct Client {
    /// The node of the URL.
    pub host: Arc<Host>,
    pub(crate) auth: Auth,
    pub(crate) transport: Transport,
    pub(crate) ip: String,
    pub(crate) forwarded_for: String,
    pub(crate) transaction: Uuid,
    /// The memory that answers may take.
    pub(crate) room: Room,
}

/// Says whether the client does not wait any more for the request with this id.
pub(crate) type Cancelled = Arc<dyn Fn(Option<&Value>) -> bool + Send + Sync>;

/// What the work for a message reports and listens to.
#[derive(Clone)]
pub(crate) struct Hooks {
    pub(crate) cancelled: Cancelled,
    /// A notification to the client. Only transports that can send one while a request runs pass it on.
    pub(crate) notify: Arc<dyn Fn(String) + Send + Sync>,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            cancelled: Arc::new(|_| false),
            notify: Arc::new(|_| {}),
        }
    }
}

/// The result of a request that is waited for without a thread. Dropping it ends what it waits for.
pub(crate) type Pending = Pin<Box<dyn Future<Output = Result<Value, McpError>> + Send>>;

/// How often a thread that waits looks whether the client is still there.
const LOOK: Duration = Duration::from_millis(10);

/// What a message has to wait for first.
type Waited = Option<(Option<Value>, Pending)>;

/// Cheap to clone: the clones share what they know.
#[derive(Clone)]
pub struct Server {
    deps: Arc<Deps>,
    info: Arc<tools::function::InfoCache>,
    /// Seconds since the epoch; tests set their own.
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

fn wall_clock() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// For a caller that cannot wait: its thread waits for `future`, which runs on `runtime`, so this is safe to call
/// also where a runtime must not be blocked on. `None` when the client left, which ends the work.
fn wait<T: Send + 'static>(
    runtime: &Handle,
    future: impl Future<Output = T> + Send + 'static,
    gone: &dyn Fn() -> bool,
) -> Option<T> {
    let (answer, waiting) = mpsc::sync_channel(1);
    let task = runtime.spawn(async move {
        let _ = answer.send(future.await);
    });
    loop {
        match waiting.recv_timeout(LOOK) {
            Ok(value) => return Some(value),
            Err(mpsc::RecvTimeoutError::Timeout) if !gone() => {}
            Err(_) => {
                task.abort();
                return None;
            }
        }
    }
}

impl Server {
    pub fn new(deps: Deps) -> Arc<Self> {
        Arc::new(Self {
            deps: Arc::new(deps),
            info: Default::default(),
            clock: Arc::new(wall_clock),
        })
    }

    #[cfg(test)]
    /// Answers one message or batch. `None` when there is nothing to send. The thread waits for functions; the
    /// transports of this crate do not.
    pub(crate) fn message(&self, client: &Client, message: &[u8], hooks: &Hooks) -> Option<String> {
        let message = match rpc::parse(message) {
            Ok(message) => message,
            Err(error) => return Some(rpc::refusal(&Value::Null, -32700, &error)),
        };
        let mut work = rpc::Work::new(message);
        let Some(first) = self.begin(client, &mut work, hooks) else {
            return work.finish().text();
        };
        let rest = self.clone().end(client.clone(), work, first, hooks.clone());
        wait(&self.deps.functions.runtime, rest, &|| false)??.text()
    }

    /// Runs the requests of `work` on this thread, up to one that has to be waited for.
    fn begin(&self, client: &Client, work: &mut rpc::Work, hooks: &Hooks) -> Waited {
        work.step(&mut |request| {
            let (cancelled, id) = (hooks.cancelled.clone(), request.id.cloned());
            let run = Run {
                server: self,
                client,
                now: (self.clock)(),
                gone: Arc::new(move || cancelled(id.as_ref())),
                notify: hooks.notify.clone(),
            };
            methods::dispatch(&run, request)
        })
    }

    /// The rest of a message that has to wait. What runs after a wait runs on the threads for blocking work.
    /// `None` when that failed.
    async fn end(
        self,
        client: Client,
        mut work: rpc::Work,
        first: (Option<Value>, Pending),
        hooks: Hooks,
    ) -> Option<rpc::Responses> {
        let mut next = Some(first);
        while let Some((id, pending)) = next.take() {
            work.complete(id, pending.await);
            if work.done() {
                break;
            }
            let (server, client, hooks) = (self.clone(), client.clone(), hooks.clone());
            (work, next) = tokio::task::spawn_blocking(move || {
                let next = server.begin(&client, &mut work, &hooks);
                (work, next)
            })
            .await
            .ok()?;
        }
        Some(work.finish())
    }
}

/// One request while it is worked on.
pub(crate) struct Run<'a> {
    pub(crate) server: &'a Server,
    pub(crate) client: &'a Client,
    /// Seconds since the epoch.
    pub(crate) now: i64,
    pub(crate) gone: Arc<dyn Fn() -> bool + Send + Sync>,
    pub(crate) notify: Arc<dyn Fn(String) + Send + Sync>,
}

impl<'a> Run<'a> {
    pub fn deps(&self) -> &'a Deps {
        &self.server.deps
    }

    /// The sender as the API knows callers, asking about `host`.
    pub fn caller(&'a self, host: Arc<Host>) -> Caller<'a> {
        Caller {
            version: ApiVersion::V3,
            host,
            auth: &self.client.auth,
            // the list of MCP let the message in; no other is asked, see `tools::allow`
            acl: Acl::ALL_FEATURES,
            transport: self.client.transport,
            client_ip: &self.client.ip,
            forwarded_for: &self.client.forwarded_for,
            transaction: self.client.transaction,
            now: self.now,
            control: Control {
                deadline: None,
                gone: Some(&*self.gone),
            },
            room: self.client.room.clone(),
            can_wait: false,
            counter: self
                .server
                .deps
                .counter
                .as_deref()
                .map(|c| c as &dyn QueryCounter),
        }
    }
}
