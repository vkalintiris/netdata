// SPDX-License-Identifier: GPL-3.0-or-later
//! The server of the Model Context Protocol: AI clients ask it for metrics, alerts, functions and logs. C: `web/mcp`.
//!
//! [`Server::message`] takes one JSON-RPC message with the rights of its sender and gives the answer. The
//! transports are around it: `/mcp` and `/sse` as [`nd_api::Mcp`], and WebSocket as [`Server::websocket`].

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

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nd_api::endpoints::AgentView;
use nd_api::endpoints::FunctionCalls;
use nd_api::selection::QueryData;
use nd_api::{Caller, Control, Host, QueryCounter};
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, Room, Transport};
use uuid::Uuid;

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
pub struct Client {
    /// The node of the URL.
    pub host: Arc<Host>,
    pub auth: Auth,
    pub acl: Acl,
    pub transport: Transport,
    pub ip: String,
    pub forwarded_for: String,
    pub transaction: Uuid,
    /// The memory that answers may take.
    pub room: Room,
}

/// What the work for a message reports and listens to.
pub struct Hooks<'a> {
    /// Whether the client does not wait any more for the request with this id.
    pub cancelled: &'a (dyn Fn(Option<&serde_json::Value>) -> bool + Sync),
    /// A notification to the client. Only transports that can send one while a request runs pass it on.
    pub notify: &'a (dyn Fn(String) + Sync),
}

impl Default for Hooks<'_> {
    fn default() -> Self {
        Self {
            cancelled: &|_| false,
            notify: &|_| {},
        }
    }
}

pub struct Server {
    deps: Deps,
    info: tools::function::InfoCache,
    /// Seconds since the epoch; tests set their own.
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

fn wall_clock() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl Server {
    pub fn new(deps: Deps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            info: Default::default(),
            clock: Box::new(wall_clock),
        })
    }

    /// Answers one message or batch. `None` when there is nothing to send.
    pub fn message(&self, client: &Client, message: &[u8], hooks: &Hooks<'_>) -> Option<String> {
        match rpc::parse(message) {
            Ok(message) => self.parsed(client, &message, hooks).text(),
            Err(error) => Some(rpc::refusal(&serde_json::Value::Null, -32700, &error)),
        }
    }

    fn parsed(
        &self,
        client: &Client,
        message: &serde_json::Value,
        hooks: &Hooks<'_>,
    ) -> rpc::Responses {
        rpc::answer(message, &mut |request| {
            let gone = || (hooks.cancelled)(request.id);
            let run = Run {
                server: self,
                client,
                now: (self.clock)(),
                gone: &gone,
                notify: hooks.notify,
            };
            methods::dispatch(&run, request)
        })
    }
}

/// One request while it is worked on.
pub(crate) struct Run<'a> {
    pub server: &'a Server,
    pub client: &'a Client,
    /// Seconds since the epoch.
    pub now: i64,
    pub gone: &'a (dyn Fn() -> bool + Sync),
    pub notify: &'a (dyn Fn(String) + Sync),
}

impl<'a> Run<'a> {
    pub fn deps(&self) -> &'a Deps {
        &self.server.deps
    }

    /// The sender as the API knows callers, asking about `host`.
    pub fn caller(&self, host: Arc<Host>) -> Caller<'a> {
        Caller {
            version: ApiVersion::V3,
            host,
            auth: &self.client.auth,
            acl: self.client.acl,
            transport: self.client.transport,
            client_ip: &self.client.ip,
            forwarded_for: &self.client.forwarded_for,
            transaction: self.client.transaction,
            now: self.now,
            control: Control {
                deadline: None,
                gone: Some(self.gone),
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
