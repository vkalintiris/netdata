// SPDX-License-Identifier: GPL-3.0-or-later
//! The endpoints behind a whole site, asked as the web server, Cloud and MCP ask.
//!
//! The answers were compared with those of the C daemon by `examples/compare.rs` against `examples/serve.rs`.

mod progress;
mod routing;
mod settings;
mod tokens;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nd_api::endpoints::*;
use nd_api::*;
use nd_http::{Auth, AuthMethod, Method, Request, Role};
use nd_text::JsonWriter;
use serde_json::Value;
use uuid::Uuid;

use crate::support::{self, Nodes, anonymous};

pub const AGENT: Uuid = Uuid::from_u128(0x4471bbcc_8981_4a77_837e_c48a5f2abaa4);
pub const NODE: Uuid = Uuid::from_u128(0xa1);
pub const CLAIM: Uuid = Uuid::from_u128(0xc1);
pub const CHILD: Uuid = Uuid::from_u128(0xc2);

/// The parts of the daemon behind the site: an agent that is claimed and streams.
pub struct World {
    pub accepting: AtomicBool,
}

/// The agent and its child.
fn nodes() -> Nodes {
    let host = |machine_guid, node_id, hostname: &str, local| {
        Arc::new(Host {
            machine_guid,
            node_id: Some(node_id),
            hostname: hostname.into(),
            local,
        })
    };
    Nodes(vec![
        host(AGENT, NODE, "agent", true),
        host(CHILD, Uuid::from_u128(0xa2), "child", false),
    ])
}

impl Cloud for World {
    fn claim_id(&self) -> Option<Uuid> {
        Some(CLAIM)
    }
    fn is_claim_id_of_any(&self, id: Uuid) -> bool {
        id == CLAIM
    }
    fn write_status(&self, json: &mut JsonWriter, _: i64) {
        json.member_add_object("cloud");
        json.object_close();
    }
}

impl ChildTokens for World {
    fn get_token(&self, caller: &Caller<'_>, _: &TokenRequest) -> Result<Reply, ApiError> {
        Ok(Reply::json(format!("\"asked {}\"", caller.host.hostname)))
    }
}

impl StreamState for World {
    fn receivers(&self) -> usize {
        3
    }
    fn accepts_children(&self) -> bool {
        self.accepting.load(Ordering::Relaxed)
    }
    fn status(&self, host: &Host) -> Option<ChildStatus> {
        Some(ChildStatus {
            db_status: "online",
            db_liveness: "stale",
            ingest_type: if host.local { "localhost" } else { "archived" },
            ingest_status: if host.local { "online" } else { "archived" },
            first: 10,
            last: 20,
        })
    }
}

impl HealthCommands for World {
    fn manage(&self, params: &Params) -> Reply {
        Reply::new(
            nd_http::ContentType::TextPlain,
            params.get("cmd").unwrap_or_default(),
        )
    }
}

/// Answers when the control tells it to stop.
struct Slow;

impl Handler for Slow {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        loop {
            call.caller.control.check()?;
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub nodes: Arc<Nodes>,
    pub world: Arc<World>,
    pub tokens: Arc<BearerTokens>,
    pub site: Site,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let world = Arc::new(World {
            accepting: AtomicBool::new(true),
        });
        let nodes = Arc::new(nodes());
        let tokens = Arc::new(BearerTokens::open(dir.path(), AGENT, false));
        let transactions = Transactions::new();
        let key = ManagementKey::open(&dir.path().join("netdata.api.key"));
        let router = Router::new()
            .on(Endpoint::Me, Me)
            .on(Endpoint::Settings, Settings::new(dir.path()))
            .on(
                Endpoint::StreamInfo,
                StreamInfo {
                    hosts: nodes.clone(),
                    streams: world.clone(),
                },
            )
            .on(
                Endpoint::Manage,
                Manage {
                    key,
                    health: world.clone(),
                },
            )
            .on(
                Endpoint::BearerProtection,
                BearerProtection {
                    agents: nodes.clone(),
                    cloud: world.clone(),
                    tokens: tokens.clone(),
                },
            )
            .on(
                Endpoint::BearerGetToken,
                BearerGetToken {
                    cloud: world.clone(),
                    tokens: tokens.clone(),
                    children: world.clone(),
                },
            )
            .on(
                Endpoint::Progress,
                ProgressEndpoint {
                    transactions: transactions.clone(),
                    ask_function: Box::new(|_| {}),
                },
            )
            .on(Endpoint::Weights, Slow);
        let site = Site {
            transactions,
            hosts: nodes.clone(),
            ..support::site(Nodes(Vec::new()), router)
        };
        Self {
            dir,
            nodes,
            world,
            tokens,
            site,
        }
    }

    pub fn send(&self, req: &Request) -> (u16, String) {
        let resp = support::send(&self.site, req);
        (resp.code, String::from_utf8(resp.body).unwrap())
    }

    pub fn get(&self, url: &str) -> (u16, String) {
        self.send(&anonymous(url))
    }

    pub fn json(&self, url: &str) -> (u16, Value) {
        let (code, body) = self.get(url);
        (code, serde_json::from_str(&body).unwrap())
    }

    pub fn put(&self, url: &str, body: &str) -> (u16, String) {
        let mut req = anonymous(url);
        req.method = Method::Put;
        req.body = body.into();
        self.send(&req)
    }
}

pub fn cloud_user() -> Auth {
    Auth {
        method: AuthMethod::Cloud,
        role: Role::Admin,
        access: access::from_name("signed-in")
            | access::from_name("same-space")
            | access::from_name("sensitive-data"),
        user_name: "a user".into(),
        account_id: Uuid::from_u128(5),
    }
}
