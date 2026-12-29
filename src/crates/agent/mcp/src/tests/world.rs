// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon that the recordings of C were made with, rebuilt: its nodes and samples over the memory engine, and the
//! functions of its plugin. Alerts are a fake that notes what it is asked. After `testing.rs` of `nd-api`.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nd_api::data::AlertInfo;
use nd_api::endpoints::{
    AgentFacts, AgentView, AlertFacts, FunctionCalls, HealthState, Link, MlFacts, MlMetrics,
    MlState, NodeFunctions, Sender, StreamFacts,
};
use nd_api::selection::{AlertValue, Health, QueryData};
use nd_api::{ApiError, BearerTokens, Caller, Cloud, Host, Hosts, Transactions};
use nd_base::{Algorithm, ChartType, DbMode, SnFlags};
use nd_contexts::{
    Backend, Catalogue, ChartRow, ContextRecord, DimensionRow, Identity, Settings, Span, Stored,
    Unreadable, model,
};
use nd_functions::{
    Access, Definition, Functions, HostFunctions, Invocation, Limits, Origin, Provider, Reply,
    Responder, ResultFormat,
};
use nd_http::{Auth, AuthMethod, Role, Transport, access};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::collect::{Anomalies, Now};
use nd_model::{
    Backfill, Chart, ChartSpec, Collected, Dimension, DimensionSpec, Hooks, HostSpec, HostTier,
    LabelSource, Labels,
};
use nd_query::Smoothing;
use nd_system_info::{BuildInfo, BuildInputs, Directories};
use nd_text::JsonWriter;
use serde_json::Value;
use uuid::Uuid;

use crate::{Alerts, AlertsQuestion, Client, Deps, Server, TransitionsQuestion};

#[derive(Default)]
struct Subsystems(OnceLock<Arc<Catalogue<Chart>>>);

impl Hooks for Subsystems {
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        model::known_dimension(chart, id)
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        model::chart_changed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        model::dimension_changed(chart, dimension);
    }
}

/// A database without rows.
struct Database(Arc<MemTier>);

fn tiers(engine: &Arc<MemTier>) -> Box<[HostTier]> {
    Box::new([HostTier {
        engine: engine.clone(),
        grouping: 1,
    }])
}

impl Backend for Database {
    fn read_contexts(&self, _: &Uuid, _: &mut dyn FnMut(ContextRecord)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_charts(&self, _: &Uuid, _: &mut dyn FnMut(ChartRow<'_>)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_dimensions(
        &self,
        _: &Uuid,
        _: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_labels(&self, _: &Uuid) -> Result<Labels, Unreadable> {
        Ok(Labels::default())
    }
    fn stored(&self, _: &Uuid, metric: &Uuid) -> Option<Stored> {
        model::stored(&tiers(&self.0), metric)
    }
    fn forget_samples(&self, _: &Uuid, _: &Uuid) {}
    fn store_context(&self, _: &Uuid, _: &ContextRecord) {}
    fn delete_context(&self, _: &Uuid, _: &str) {}
    fn delete_metric(&self, _: &Uuid) {}
    fn send_updates(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn send_snapshot(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn host_surveyed(&self, _: &Uuid) {}
    fn host_retention_changed(&self, _: &Uuid, _: Option<Span>) {}
}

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

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn add_chart(host: &Arc<nd_model::Host>, chart: &Value, now: i64) {
    let (type_id, id) = text(chart, "id").split_once('.').unwrap();
    let update_every = number(chart, "update_every") as u32;
    let spec = ChartSpec {
        type_id,
        id,
        name: text(chart, "name").split_once('.').unwrap().1,
        title: text(chart, "title"),
        units: text(chart, "units"),
        family: text(chart, "family"),
        context: text(chart, "context"),
        plugin: chart["plugin"].as_str().unwrap_or("fixture"),
        module: chart["module"].as_str().unwrap_or("mod"),
        priority: number(chart, "priority") as i32,
        update_every,
        chart_type: match text(chart, "type") {
            "area" => ChartType::Area,
            "stacked" => ChartType::Stacked,
            _ => ChartType::Line,
        },
        obsolete: false,
        hidden: false,
        store_first: false,
    };
    let defined = host.define_chart(&spec, now).unwrap();
    defined.change_labels(|labels| {
        for pair in list(chart, "labels") {
            let [key, value] = [&pair[0], &pair[1]].map(|v| v.as_str().unwrap_or_default());
            labels.set(key, value, LabelSource::AUTO);
        }
    });
    let dimensions: Vec<_> = list(chart, "dimensions")
        .iter()
        .map(|d| {
            let spec = DimensionSpec {
                id: text(d, "id"),
                name: text(d, "name"),
                algorithm: match text(d, "algorithm") {
                    "incremental" => Algorithm::Incremental,
                    _ => Algorithm::Absolute,
                },
                hidden: d["hidden"] == true,
                ..DimensionSpec::default()
            };
            defined.define_dimension(&spec, now).unwrap()
        })
        .collect();

    let anomalous: Vec<(u64, u64)> = list(chart, "anomalous")
        .iter()
        .map(|a| (a[0].as_u64().unwrap(), a[1].as_u64().unwrap()))
        .collect();
    let clock = Now {
        wall: now as u64 * 1_000_000,
        since_boot: 1,
    };
    for (row, values) in list(chart, "rows").iter().enumerate() {
        let end = number(chart, "first") + row as i64 * i64::from(update_every);
        let mut points = defined
            .begin_points(clock, update_every, end, end, Anomalies::Child)
            .unwrap();
        for (column, dimension) in dimensions.iter().enumerate() {
            let value = values[column].as_f64().unwrap_or(f64::NAN);
            let flags = if anomalous.contains(&(row as u64, column as u64)) {
                SnFlags::NONE
            } else {
                SnFlags::NOT_ANOMALOUS
            };
            let collected = Collected::Integer(value as i64);
            points.store(dimension, collected, value, flags).unwrap();
        }
        points.finish();
    }
    for dimension in &dimensions {
        model::collect_sample(dimension);
    }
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
        let spec: Value = serde_json::from_str(include_str!("fixtures/spec.json")).unwrap();
        let now = number(&spec, "now");
        let engine = Arc::new(MemTier::new(MemoryMode::Alloc, 3600, 1));
        let hooks = Arc::new(Subsystems::default());
        let catalogue = hooks
            .0
            .get_or_init(|| {
                let database = Box::new(Database(engine.clone()));
                Arc::new(Catalogue::new(Settings::default(), database, now))
            })
            .clone();
        let hosts = nd_model::Hosts::new(
            nd_model::Settings {
                gap_when_lost: 3,
                backfill: Backfill::New,
                cleanup_obsolete_charts_after: 3600,
                cleanup_orphan_hosts_after: 3600,
                cleanup_ephemeral_hosts_after: 3600,
            },
            hooks.clone(),
        );
        let define = |host: &Value, local: bool| {
            let spec = HostSpec {
                machine_guid: text(host, "guid"),
                hostname: text(host, "hostname"),
                registry_hostname: "",
                os: "linux",
                timezone: "UTC",
                abbreviated_timezone: "UTC",
                utc_offset: 0,
                program_name: "netdata",
                program_version: "v2",
                update_every: 1,
                ephemeral: false,
                system: Arc::default(),
                mode: DbMode::Alloc,
                history: 3600,
                tiers: tiers(&engine),
            };
            let defined = if local {
                hosts.define_localhost(&spec, now).unwrap()
            } else {
                Arc::clone(&hosts.define_host(&spec, now).unwrap())
            };
            let identity = Identity {
                hostname: text(host, "hostname").into(),
                node_id: None,
            };
            model::attach_host(
                &defined,
                catalogue.add_host(defined.machine_guid, identity, false),
            );
            let node = Arc::new(Host {
                machine_guid: defined.machine_guid,
                node_id: None,
                hostname: text(host, "hostname").to_string(),
                local,
            });
            (defined, node)
        };
        let mut known = vec![define(&spec["agent"], true).1];
        for host in list(&spec, "hosts") {
            let (defined, node) = define(host, false);
            known.push(node);
            for chart in list(host, "charts") {
                add_chart(&defined, chart, now);
            }
        }
        catalogue.tick(now, nd_contexts::Cloud::Unclaimed);
        while catalogue.work() {}
        catalogue.tick(now + 1, nd_contexts::Cloud::Unclaimed);

        let asked: Arc<Mutex<Vec<Asked>>> = Arc::default();
        let functions = Arc::new(Functions::new(Limits::default()));
        let of_agent = functions.host(());
        let plugin: Value = serde_json::from_str(include_str!("fixtures/functions.json")).unwrap();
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
            contexts: catalogue.clone(),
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
            contexts: catalogue,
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
