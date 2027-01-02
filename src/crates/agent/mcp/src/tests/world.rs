// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon that the recordings of C were made with, rebuilt: its nodes and samples over the memory engine, and the
//! functions of its plugin. Alerts are a fake that notes what it is asked. Hosts, charts and samples are those of
//! `tests/fixtures/spec.json`.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nd_api::data::AlertInfo;
use nd_api::endpoints::{
    AgentFacts, AgentView, AlertFacts, FunctionCalls, HealthState, Link, MlFacts, MlMetrics,
    MlState, NodeFunctions, Sender, StreamFacts,
};
use nd_api::selection::{AlertValue, Health, QueryData};
use nd_api::{ApiError, BearerTokens, Caller, Cloud, Host, Hosts, Transactions};
use nd_functions::{
    Access, Definition, Functions, HostFunctions, Invocation, Limits, Origin, Provider, Reply,
    Responder, ResultFormat,
};
use nd_http::{Auth, AuthMethod, Role, Transport, access};
use nd_model::Chart;
use nd_query::Smoothing;
use nd_system_info::{BuildInfo, BuildInputs, Directories};
use nd_text::JsonWriter;
use serde_json::Value;
use uuid::Uuid;

use crate::{Alerts, AlertsQuestion, Client, Deps, Hooks, Server, TransitionsQuestion};

/// Everything the daemon knows that this crate does not ask about.
struct Quiet;

impl Health for Quiet {
    fn alerts(&self, _: &Arc<Chart>) -> Vec<AlertInfo> {
        Vec::new()
    }
    fn alert(&self, _: &Arc<Chart>, _: &str) -> Option<AlertValue> {
        None
    }
    fn versions(&self) -> (u64, u64) {
        (0, 0)
    }
}

impl Cloud for Quiet {
    fn claim_id(&self) -> Option<Uuid> {
        None
    }
    fn is_claim_id_of_any(&self, _: Uuid) -> bool {
        false
    }
    fn write_status(&self, _: &mut JsonWriter, _: i64) {}
}

impl AlertFacts for Quiet {
    fn health(&self, _: &Arc<nd_model::Host>) -> HealthState {
        HealthState::Disabled
    }
    fn versions(&self, _: &Arc<nd_model::Host>) -> (u64, u64) {
        (0, 0)
    }
    fn write_chart_alarms(&self, _: &Arc<Chart>, _: &mut JsonWriter) {}
}

impl StreamFacts for Quiet {
    fn source(&self, _: &Arc<nd_model::Host>) -> Option<Link> {
        None
    }
    fn offline_reason(&self, _: &Arc<nd_model::Host>) -> Option<&'static str> {
        None
    }
    fn sender(&self, _: &Arc<nd_model::Host>) -> Option<Sender> {
        None
    }
    fn write_parents(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
    fn write_path(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
}

impl MlFacts for Quiet {
    fn state(&self, _: &Arc<nd_model::Host>) -> MlState {
        MlState {
            status: "disabled",
            kind: "disabled",
        }
    }
    fn metrics(&self, _: &Arc<nd_model::Host>) -> Option<MlMetrics> {
        None
    }
    fn write_info(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
}

impl AgentFacts for Quiet {
    fn started(&self) -> i64 {
        0
    }
    fn nodes_version(&self) -> u64 {
        1
    }
    fn write_functions(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
    fn write_chart_functions(&self, _: &Arc<Chart>, _: &mut JsonWriter) {}
    fn dyncfg_available(&self, _: &Arc<nd_model::Host>) -> bool {
        false
    }
}

struct Nodes {
    known: Vec<Arc<Host>>,
    /// Those of the agent.
    functions: Arc<HostFunctions>,
}

impl Hosts for Nodes {
    fn localhost(&self) -> Arc<Host> {
        self.known.first().cloned().unwrap_or_default()
    }
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        let guid = Uuid::try_parse(guid).ok()?;
        self.known.iter().find(|h| h.machine_guid == guid).cloned()
    }
    fn by_node_id(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_hostname(&self, hostname: &str) -> Option<Arc<Host>> {
        self.known.iter().find(|h| h.hostname == hostname).cloned()
    }
    fn all(&self) -> Vec<Arc<Host>> {
        self.known.clone()
    }
}

impl NodeFunctions for Nodes {
    fn of(&self, machine_guid: &Uuid) -> Option<Arc<HostFunctions>> {
        (*machine_guid == self.localhost().machine_guid).then(|| self.functions.clone())
    }
}

/// What a function was asked: the command, the seconds it had, who asked and the payload.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asked {
    pub command: String,
    pub timeout_s: i64,
    pub source: String,
    pub payload: Value,
}

/// The plugin of the recordings.
struct Plugin {
    function: Value,
    asked: Arc<Mutex<Vec<Asked>>>,
}

impl Provider for Plugin {
    fn start(&self, call: Invocation, responder: Responder) {
        let command = String::from_utf8_lossy(call.command.as_ref()).into_owned();
        self.asked.lock().unwrap().push(Asked {
            command: command.clone(),
            timeout_s: i64::from(call.timeout_s),
            source: String::from_utf8_lossy(call.source.as_ref()).into_owned(),
            payload: call
                .payload
                .as_ref()
                .map_or(Value::Null, |p| serde_json::from_slice(p).unwrap()),
        });
        let f = self.function.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(f["delay"].as_u64().unwrap()));
            let info = command.ends_with(" info") && f["info"].is_string();
            let (status, format, body) = if info {
                (200, "application/json", &f["info"])
            } else {
                let status = f["code"].as_u64().unwrap() as u16;
                (status, f["content_type"].as_str().unwrap(), &f["data"])
            };
            let format = if format == "application/json" {
                ResultFormat::Json
            } else {
                ResultFormat::Plain
            };
            responder.respond(Reply::new(status, format, body.as_str().unwrap()));
        });
    }
}

/// The calls of a hanging function.
#[derive(Default)]
pub(crate) struct Hanging {
    pub waiting: Mutex<Vec<Responder>>,
    pub cancelled: AtomicUsize,
}

impl Hanging {
    pub fn calls(&self) -> usize {
        self.waiting.lock().unwrap().len()
    }

    pub fn cancelled(&self) -> usize {
        self.cancelled.load(Relaxed)
    }
}

struct Hangs(Arc<Hanging>);

impl Provider for Hangs {
    fn start(&self, call: Invocation, responder: Responder) {
        if call.command.ends_with(" info") {
            let info = r#"{"v":1,"status":200,"type":"table","accepted_params":["info"],"required_params":[]}"#;
            responder.respond(Reply::new(200, ResultFormat::Json, info));
        } else {
            self.0.waiting.lock().unwrap().push(responder);
        }
    }

    fn cancel(&self, _: Uuid) {
        self.0.cancelled.fetch_add(1, Relaxed);
    }
}

/// Alerts that only note their questions, and answer with an object that says which it was.
#[derive(Default)]
pub(crate) struct Noted {
    pub list: Mutex<Vec<AlertsQuestion>>,
    pub transitions: Mutex<Vec<TransitionsQuestion>>,
}

impl Alerts for Noted {
    fn list(&self, _: &Caller<'_>, question: &AlertsQuestion) -> Result<Vec<u8>, ApiError> {
        self.list.lock().unwrap().push(question.clone());
        Ok(br#"{"alerts":[]}"#.to_vec())
    }
    fn transitions(
        &self,
        _: &Caller<'_>,
        question: &TransitionsQuestion,
    ) -> Result<Vec<u8>, ApiError> {
        self.transitions.lock().unwrap().push(question.clone());
        Ok(br#"{"transitions":[]}"#.to_vec())
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn number(value: &Value, key: &str) -> i64 {
    value[key].as_i64().unwrap_or_default()
}

/// The message that calls a tool.
pub(crate) fn tool_call(id: u64, name: &str, arguments: Value) -> Value {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}})
}

pub(crate) struct World {
    pub server: Arc<Server>,
    pub alerts: Arc<Noted>,
    pub asked: Arc<Mutex<Vec<Asked>>>,
    pub nodes: Arc<dyn Hosts>,
    /// The time of the recordings, which a test may move.
    pub now: Arc<AtomicI64>,
    functions: Arc<HostFunctions>,
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}

impl World {
    pub fn new() -> Self {
        let spec: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/spec.json")).unwrap();
        let now = number(&spec, "now");
        let nd_model_test::World { hosts, contexts } = nd_model_test::World::recorded(&spec);
        let children = spec["hosts"].as_array().into_iter().flatten();
        let known = std::iter::once(&spec["agent"])
            .chain(children)
            .enumerate()
            .map(|(at, host)| {
                Arc::new(Host {
                    machine_guid: text(host, "guid").parse().unwrap(),
                    node_id: None,
                    hostname: text(host, "hostname").to_string(),
                    local: at == 0,
                })
            })
            .collect();

        let asked: Arc<Mutex<Vec<Asked>>> = Arc::default();
        let functions = Arc::new(Functions::new(Limits::default()));
        let of_agent = functions.host(());
        let plugin: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/functions.json")).unwrap();
        for function in plugin.as_array().unwrap() {
            let definition = Definition {
                name: text(function, "name").as_bytes(),
                help: text(function, "help").as_bytes(),
                tags: text(function, "tags").as_bytes(),
                timeout_s: number(function, "timeout") as i32,
                priority: 100,
                version: number(function, "version") as u32,
                access: Access(number(function, "access") as u32),
            };
            let provider = Arc::new(Plugin {
                function: function.clone(),
                asked: asked.clone(),
            });
            assert!(of_agent.register(Origin::Plugin, definition, provider));
        }

        // the daemon's own, which `execute_function` must not run
        let config = Definition {
            name: b"config",
            help: b"",
            tags: b"hidden",
            timeout_s: 10,
            priority: 100,
            version: 1,
            access: Access(access::ANONYMOUS_DATA),
        };
        let provider = Arc::new(Plugin {
            function: Value::Null,
            asked: asked.clone(),
        });
        assert!(of_agent.register(Origin::Daemon, config, provider));

        let nodes = Arc::new(Nodes {
            known,
            functions: of_agent.clone(),
        });
        let data = Arc::new(QueryData {
            hosts: hosts.clone(),
            contexts: contexts.clone(),
            agents: nodes.clone(),
            health: Arc::new(Quiet),
            smoothing: Smoothing::default(),
            max_cells: 20_000_000,
            threads: 2,
            nodes_version: Box::new(|| 1),
            transactions: Transactions::new(),
        });
        let directory = tempfile::tempdir().unwrap();
        let quiet = Arc::new(Quiet);
        let view = Arc::new(AgentView {
            hosts,
            contexts,
            build: Arc::new(BuildInfo::new(BuildInputs {
                version: String::new(),
                configure: String::new(),
                sqlite_version: String::new(),
                directories: Directories::default(),
            })),
            cloud: quiet.clone(),
            bearer: Arc::new(BearerTokens::open(directory.path(), Uuid::nil(), false)),
            alerts: quiet.clone(),
            streams: quiet.clone(),
            ml: quiet.clone(),
            agent: quiet,
        });
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let alerts: Arc<Noted> = Arc::default();
        let clock = Arc::new(AtomicI64::new(now));
        let mut server = Server::new(Deps {
            data,
            view,
            functions: FunctionCalls {
                functions,
                nodes: nodes.clone(),
                runtime: runtime.handle().clone(),
                transactions: Transactions::new(),
            },
            alerts: alerts.clone(),
            version: "v2.13.0".into(),
            preview_key: None,
            bearer_protected: Box::new(|| false),
            counter: None,
        });
        let at = clock.clone();
        Arc::get_mut(&mut server).unwrap().clock = Arc::new(move || at.load(Relaxed));
        Self {
            server,
            alerts,
            asked,
            nodes,
            now: clock,
            functions: of_agent,
            _runtime: runtime,
            _directory: directory,
        }
    }

    fn add(&self, name: &str, needs: u32, info: &Value, data: &str) {
        let definition = Definition {
            name: name.as_bytes(),
            help: b"",
            tags: b"top",
            timeout_s: 10,
            priority: 100,
            version: 3,
            access: Access(needs),
        };
        let function = serde_json::json!({
            "delay": 0, "code": 200, "content_type": "application/json", "data": data,
            "info": info.to_string(),
        });
        let provider = Arc::new(Plugin {
            function,
            asked: self.asked.clone(),
        });
        assert!(
            self.functions
                .register(Origin::Plugin, definition, provider)
        );
    }

    /// A function of the agent besides those of the recordings, with what it says of itself.
    pub fn register(&self, name: &str, info: &Value) {
        let data = r#"{"status":200,"type":"traces"}"#;
        self.add(name, access::ANONYMOUS_DATA, info, data);
    }

    /// One whose answer is `data`.
    pub fn register_large(&self, name: &str, info: &Value, data: &str) {
        self.add(name, access::ANONYMOUS_DATA, info, data);
    }

    /// One that only callers with `needs` may run.
    pub fn register_needing(&self, name: &str, needs: u32) {
        let info =
            serde_json::json!({"v": 1, "status": 200, "type": "table", "required_params": []});
        self.add(name, needs, &info, r#"{"status":200,"type":"text"}"#);
    }

    /// A function of the agent that answers what it is asked about itself, and nothing else until it is told to.
    pub fn register_hanging(&self, name: &str) -> Arc<Hanging> {
        let hanging: Arc<Hanging> = Arc::default();
        let definition = Definition {
            name: name.as_bytes(),
            help: b"",
            tags: b"top",
            timeout_s: 60,
            priority: 100,
            version: 1,
            access: Access(access::ANONYMOUS_DATA),
        };
        let provider = Arc::new(Hangs(hanging.clone()));
        assert!(
            self.functions
                .register(Origin::Plugin, definition, provider)
        );
        hanging
    }

    /// Somebody who did not sign in, on the machine of the agent.
    pub fn anonymous(&self) -> Client {
        self.client(Auth {
            role: Role::Any,
            access: access::ANONYMOUS_DATA,
            ..Auth::default()
        })
    }

    pub fn admin(&self) -> Client {
        self.client(Auth {
            method: AuthMethod::God,
            role: Role::Admin,
            access: access::ALL,
            ..Auth::default()
        })
    }

    /// What the server answers to a request.
    pub fn ask(&self, client: &Client, message: &Value) -> Value {
        let message = message.to_string();
        let answer = self
            .server
            .message(client, message.as_bytes(), &Hooks::default());
        serde_json::from_str(&answer.unwrap()).unwrap()
    }

    pub fn call(&self, client: &Client, tool: &str, arguments: Value) -> Value {
        self.ask(client, &tool_call(1, tool, arguments))
    }

    pub fn client(&self, auth: Auth) -> Client {
        Client {
            host: self.nodes.localhost(),
            auth,
            transport: Transport::Tcp,
            ip: "localhost".into(),
            forwarded_for: String::new(),
            transaction: Uuid::nil(),
            room: Default::default(),
        }
    }
}
