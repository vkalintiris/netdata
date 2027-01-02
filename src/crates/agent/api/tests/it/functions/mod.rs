// SPDX-License-Identifier: GPL-3.0-or-later
//! `function`, `functions` and `config` behind a whole site, with the real registries of functions and configurations.
//!
//! The statuses and bodies of refusals, and the headers, are those that the C daemon gave to the same requests with
//! a plugin that had the same functions.

mod calls;
mod config;
mod nodes;

use std::sync::{Arc, OnceLock};

use nd_api::endpoints::*;
use nd_api::*;
use nd_dyncfg::{Cmds, ConfigType, Declaration, DynCfg, SourceType, Status};
use nd_functions::{
    Access, Definition, Functions, HostFunctions, Invocation, Limits, Origin, Provider, Responder,
    local,
};
use nd_http::{Auth, AuthMethod, ContentType, Method, Request, Response, Role};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::support::{self, AGENT, Nodes, anonymous, request};

struct Registered(Arc<HostFunctions>);

impl NodeFunctions for Registered {
    fn of(&self, machine_guid: &Uuid) -> Option<Arc<HostFunctions>> {
        (*machine_guid == AGENT).then(|| self.0.clone())
    }
}

/// A plugin that never answers, and remembers that it was told to give up.
#[derive(Default)]
pub struct Silent {
    pub cancelled: OnceLock<Uuid>,
    pub timeout_s: OnceLock<i32>,
    pending: std::sync::Mutex<Vec<Responder>>,
}

impl Provider for Silent {
    fn start(&self, call: Invocation, responder: Responder) {
        let _ = self.timeout_s.set(call.timeout_s);
        responder.progress(3, 4);
        self.pending.lock().unwrap().push(responder);
    }
    fn cancel(&self, transaction: Uuid) {
        let _ = self.cancelled.set(transaction);
    }
}

/// The configurations of the fixture plugin of the comparison with C.
struct Owner;

impl nd_dyncfg::Configurable for Owner {
    fn handle(&self, request: &nd_dyncfg::Request<'_>) -> nd_functions::Reply {
        use nd_dyncfg::Action;
        let json = |status, body: &str| nd_functions::Reply::json(status, body.to_string());
        match request.action {
            Action::Get => json(200, r#"{"url":"http://127.0.0.1/","update_every":5}"#),
            Action::Schema => json(200, r#"{"jsonSchema":{"type":"object"}}"#),
            _ => nd_dyncfg::message(202, "accepted"),
        }
    }
}

pub struct Fixture {
    pub site: Arc<Site>,
    pub silent: Arc<Silent>,
    pub transactions: Arc<Transactions>,
    pub functions: Arc<Functions>,
    _dyncfg: Arc<DynCfg>,
    pub runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

fn register(on: &HostFunctions, name: &str, access: u32, provider: Arc<dyn Provider>) {
    let definition = Definition {
        name: name.as_bytes(),
        help: b"A test function",
        tags: b"top",
        timeout_s: 10,
        priority: 0,
        version: 1,
        access: Access(access),
    };
    assert!(on.register(Origin::Daemon, definition, provider));
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let functions = Arc::new(Functions::new(Limits::default()));
        let host = functions.host(());
        let transactions = Transactions::new();
        let echo = local(|call| {
            let payload = call.payload.as_deref().map(String::from_utf8_lossy);
            let body = json!({"command": call.command, "payload": payload, "source": call.source});
            nd_functions::Reply::json(200, body.to_string())
        });
        register(&host, "fx-table", 0, echo.clone());
        register(&host, "fx-admin", nd_http::access::ALL, echo.clone());
        register(&host, "__fx-hidden", 0, echo);
        let page = local(|_| {
            let format = nd_functions::ResultFormat::Html;
            nd_functions::Reply::new(200, format, "<p>page</p>")
        });
        register(&host, "fx-page", 0, page);
        let silent = Arc::new(Silent::default());
        register(&host, "fx-slow", 0, silent.clone());
        assert!(register_api_calls(
            &host,
            "fxhost".into(),
            transactions.clone()
        ));

        let settings = nd_dyncfg::Settings {
            varlib_dir: dir.path().into(),
            user_config_dir: dir.path().into(),
            stock_config_dir: dir.path().into(),
            host: AGENT,
        };
        let agent = || nd_dyncfg::Agent {
            machine_guid: AGENT.to_string(),
            node_id: None,
            name: "fxhost".into(),
        };
        let dyncfg = DynCfg::new(settings, host.clone(), runtime.handle().clone(), agent);
        let declare = |id, config_type, cmds: &[Cmds]| {
            let declaration = Declaration {
                id,
                path: "/collectors/fx",
                status: Status::Accepted,
                config_type,
                source_type: SourceType::Internal,
                source: "fixture",
                cmds: Cmds(cmds.iter().fold(0, |all, cmd| all | cmd.0)),
                view_access: Access(0),
                edit_access: Access(0),
            };
            assert!(dyncfg.add(&declaration, Arc::new(Owner)));
        };
        declare(
            "fx:single",
            ConfigType::Single,
            &[Cmds::SCHEMA, Cmds::GET, Cmds::UPDATE],
        );
        declare(
            "fx:tmpl",
            ConfigType::Template,
            &[Cmds::SCHEMA, Cmds::ADD, Cmds::TEST],
        );

        let nodes = Arc::new(Registered(host));
        let calls = FunctionCalls {
            functions: functions.clone(),
            nodes: nodes.clone(),
            runtime: runtime.handle().clone(),
            transactions: transactions.clone(),
        };
        let router = Router::new()
            .on(Endpoint::Function, FunctionEndpoint(calls.clone()))
            .on(Endpoint::FunctionsV1, FunctionsV1(nodes))
            .on(Endpoint::Config, ConfigEndpoint(calls));
        let site = Arc::new(Site {
            transactions: transactions.clone(),
            ..support::site(Nodes(vec![support::agent()]), router)
        });
        Self {
            site,
            silent,
            transactions,
            functions,
            _dyncfg: dyncfg,
            runtime,
            _dir: dir,
        }
    }

    pub fn send(&self, req: &Request) -> Response {
        support::send(&self.site, req)
    }

    pub fn ask(&self, req: &Request) -> (u16, Value) {
        let resp = self.send(req);
        assert_eq!(resp.content_type, ContentType::Json, "{:?}", resp.body);
        (resp.code, serde_json::from_slice(&resp.body).unwrap())
    }

    pub fn get(&self, url: &str) -> (u16, Value) {
        self.ask(&anonymous(url))
    }

    pub fn admin(&self, url: &str, body: &str) -> (u16, Value) {
        let mut req = admin(url);
        if !body.is_empty() {
            req.method = Method::Post;
            req.body = body.into();
        }
        self.ask(&req)
    }
}

pub fn admin(url: &str) -> Request {
    let mut req = request(url);
    req.client.ip = "127.0.0.1".into();
    req.auth = Auth {
        method: AuthMethod::Bearer,
        role: Role::Admin,
        access: nd_http::access::ALL,
        user_name: "tester".into(),
        account_id: Uuid::from_u128(9),
    };
    req
}

pub const SIGN_IN: &str = "You need to be authenticated via Netdata Cloud Single-Sign-On (SSO) to access this \
    feature. Sign-in on this dashboard, or access your Netdata via https://app.netdata.cloud.";

pub fn refusal(status: u16, message: &str) -> (u16, Value) {
    (status, json!({"status": status, "errorMessage": message}))
}
