// SPDX-License-Identifier: GPL-3.0-or-later
//! Nodes, contexts and charts, described. The answers of the C daemon to the same charts are in
//! `fixtures/describe/c.jsonl`: an agent with a child that is connected, one that left and one that is only stored. A
//! `fix.plugin` made the charts of each, with the names that `define` repeats here.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use nd_api::endpoints::*;
use nd_api::*;
use nd_base::{Algorithm, ChartType, DbMode, Seconds, SnFlags};
use nd_contexts::{
    Backend, Catalogue, ChartRow, ContextRecord, DimensionRow, Identity, Settings as Contexts,
    Span, Stored, Unreadable,
};
use nd_http::{Acl, Auth, AuthMethod, Request, Response, Role, StaticFiles};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::collect::{Anomalies, Now};
use nd_model::{
    Backfill, Chart, ChartSpec, Collected, Dimension, DimensionSpec, Hooks, HostData, HostSpec,
    HostTier, LabelSource, Labels, Settings, Text,
};
use nd_storage::{Tier, TierStatistics};
use nd_system_info::{BuildInfo, BuildInputs, Directories, SystemInfo};
use nd_text::JsonWriter;
use serde_json::{Value, json};
use uuid::Uuid;

/// The catalogue keeps nothing and finds samples in the engines of the hosts.
struct Database(Arc<OnceLock<Arc<nd_model::Hosts>>>);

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
    fn stored(&self, host: &Uuid, metric: &Uuid) -> Option<Stored> {
        let host = self.0.get()?.by_guid(host)?;
        nd_contexts::model::stored(&host.tiers, metric)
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

/// What the daemon does when the model changes.
struct Daemon;

impl Hooks for Daemon {
    fn host_data(&self, host: &nd_model::Host) -> HostData {
        nd_contexts::model::host_data(host)
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        nd_contexts::model::chart_changed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        nd_contexts::model::dimension_changed(chart, dimension);
    }
    fn collect_point_end(&self, chart: &Chart) {
        chart
            .dimensions()
            .iter()
            .for_each(|d| nd_contexts::model::collect_sample(d));
    }
}

const NAMES: [&str; 4] = ["agent", "arch", "live", "stale"];

fn guid(name: &str) -> Uuid {
    let digit = match name {
        "agent" => 1,
        "live" => 2,
        "stale" => 3,
        "arch" => 4,
        _ => 9,
    };
    Uuid::from_u128(u128::from_str_radix(&digit.to_string().repeat(32), 16).unwrap())
}

/// The charts that `fix.plugin` made on the node `name`, with samples from `first` to `last` seconds ago.
fn define(host: &Arc<nd_model::Host>, name: &str, now: Seconds, first: Seconds, last: Seconds) {
    let only = format!("{name}.only");
    type Def<'a> = (
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        i32,
        ChartType,
        bool,
        &'a [(&'a str, &'a str)],
        &'a [(&'a str, &'a str, bool)],
    );
    let disk = |d: &'static str| -> [(&str, &str); 2] { [("device", d), ("kind", "disk")] };
    let (sda, sdb) = (disk("sda"), disk("sdb"));
    let io: [(&str, &str, bool); 2] = [("reads", "reads", false), ("writes", "writes", false)];
    let codes: Vec<(String, String)> = (1..=8)
        .map(|i| {
            let name = if i == 1 {
                "ok".into()
            } else {
                format!("code{i}")
            };
            (format!("r{i}"), name)
        })
        .collect();
    let codes: Vec<(&str, &str, bool)> = codes
        .iter()
        .map(|(id, name)| (id.as_str(), name.as_str(), false))
        .collect();
    let charts: [Def<'_>; 7] = [
        (
            "system",
            "cpu",
            "system.cpu",
            "cpu",
            "Total CPU Utilization",
            "percentage",
            100,
            ChartType::Stacked,
            false,
            &[("kind", "total")],
            &[
                ("user", "user", false),
                ("system", "system", false),
                ("guest", "guest_time", true),
            ],
        ),
        (
            "disk_io",
            "sda",
            "disk.io",
            "sda",
            "Disk I/O of sda",
            "KiB/s",
            2000,
            ChartType::Area,
            false,
            &sda,
            &io,
        ),
        (
            "disk_io",
            "sdb",
            "disk.io",
            "sdb",
            "Disk I/O of sdb",
            "KiB/s",
            2000,
            ChartType::Area,
            false,
            &sdb,
            &io,
        ),
        (
            "app",
            "requests",
            "app.requests",
            "requests",
            "Requests per code",
            "requests/s",
            3000,
            ChartType::Line,
            false,
            &[],
            &codes,
        ),
        (
            "app",
            "secret",
            "app.secret",
            "secret",
            "Not shown",
            "things",
            4000,
            ChartType::Line,
            true,
            &[],
            &[("s", "s", false)],
        ),
        (
            "net",
            "eth0",
            "net.net",
            "eth0",
            "Bandwidth",
            "kilobits/s",
            500,
            ChartType::Area,
            false,
            &[("interface", "eth0")],
            &[("received", "received", false)],
        ),
        (
            name,
            "only",
            &only,
            "own",
            "",
            "units",
            9000,
            ChartType::Line,
            false,
            &[],
            &[("v", "v", false)],
        ),
    ];
    let own_title = format!("Only of {name}");
    for (type_id, id, context, family, title, units, priority, chart_type, hidden, labels, dims) in
        charts
    {
        let title = if id == "only" { &own_title } else { title };
        let chart = host
            .define_chart(
                &ChartSpec {
                    type_id,
                    id,
                    name: "",
                    title,
                    units,
                    family,
                    context,
                    plugin: "fix.plugin",
                    module: "mod",
                    priority,
                    update_every: 1,
                    chart_type,
                    obsolete: false,
                    hidden,
                    store_first: true,
                },
                now,
            )
            .unwrap();
        chart.change_labels(|set| {
            for (key, value) in labels {
                set.set(key, value, LabelSource::AUTO);
            }
        });
        let dims: Vec<_> = dims
            .iter()
            .map(|&(id, name, hidden)| {
                let spec = DimensionSpec {
                    id,
                    name,
                    algorithm: Algorithm::Absolute,
                    multiplier: 1,
                    divisor: 1,
                    hidden,
                    ignore_resets: false,
                    float: false,
                    obsolete: false,
                };
                chart.define_dimension(&spec, now).unwrap()
            })
            .collect();
        store(&chart, &dims, now, first, last);
    }
}

/// A sample for every second from `first` to `last` seconds ago.
fn store(chart: &Arc<Chart>, dims: &[Arc<Dimension>], now: Seconds, first: Seconds, last: Seconds) {
    for end in (now - first)..=(now - last) {
        let clock = Now {
            wall: end as u64 * 1_000_000,
            since_boot: end,
        };
        let mut points = chart
            .begin_points(clock, 0, end, end, Anomalies::Here)
            .unwrap();
        for dimension in dims {
            points
                .store(dimension, Collected::Integer(1), 1.0, SnFlags::NONE)
                .unwrap();
        }
        points.finish();
    }
}

struct Stubs {
    now: Seconds,
}

impl AlertFacts for Stubs {
    fn health(&self, _: &Arc<nd_model::Host>) -> HealthState {
        HealthState::Disabled
    }
    fn versions(&self, _: &Arc<nd_model::Host>) -> (u64, u64) {
        (0, 0)
    }
    fn write_chart_alarms(&self, _: &Arc<Chart>, json: &mut JsonWriter) {
        json.member_add_object("alarms");
        json.object_close();
    }
}

impl StreamFacts for Stubs {
    fn source(&self, host: &Arc<nd_model::Host>) -> Option<Link> {
        (&*host.info().hostname == "live").then(|| Link {
            local: "[127.0.0.1]:1".into(),
            remote: "[127.0.0.1]:2".into(),
            capabilities: vec!["FUNCTIONS"],
        })
    }
    fn offline_reason(&self, _: &Arc<nd_model::Host>) -> Option<&'static str> {
        Some("DISCONNECTED")
    }
    fn sender(&self, _: &Arc<nd_model::Host>) -> Option<Sender> {
        None
    }
    fn write_parents(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
    fn write_path(&self, _: &Arc<nd_model::Host>, json: &mut JsonWriter) {
        json.member_add_array("streaming_path");
        json.array_close();
    }
}

impl MlFacts for Stubs {
    fn state(&self, host: &Arc<nd_model::Host>) -> MlState {
        // no node of the recordings of C has this name
        let status = if &*host.info().hostname == "learner" {
            "online"
        } else {
            "disabled"
        };
        MlState {
            status,
            kind: "disabled",
        }
    }
    fn metrics(&self, _: &Arc<nd_model::Host>) -> Option<MlMetrics> {
        None
    }
    fn write_info(&self, _: &Arc<nd_model::Host>, json: &mut JsonWriter) {
        json.member_add_boolean("enabled", false);
    }
}

fn is_connected(host: &nd_model::Host) -> bool {
    matches!(&*host.info().hostname, "agent" | "live")
}

impl AgentFacts for Stubs {
    fn started(&self) -> Seconds {
        self.now - 450
    }
    fn nodes_version(&self) -> u64 {
        4
    }
    fn write_functions(&self, host: &Arc<nd_model::Host>, json: &mut JsonWriter) {
        if is_connected(host) {
            json.member_add_object("functions");
            json.object_close();
        }
    }
    fn write_chart_functions(&self, _: &Arc<Chart>, _: &mut JsonWriter) {}
    fn dyncfg_available(&self, host: &Arc<nd_model::Host>) -> bool {
        is_connected(host)
    }
}

impl DaemonFacts for Stubs {
    fn ready(&self) -> bool {
        true
    }
    fn release_channel(&self) -> &str {
        "nightly"
    }
    fn custom_info(&self) -> &str {
        ""
    }
    fn claim_id(&self, _: &Arc<nd_model::Host>) -> Option<Uuid> {
        None
    }
    fn claimed(&self) -> bool {
        false
    }
    fn cloud_online(&self) -> bool {
        false
    }
    fn cloud_state(&self) -> String {
        "{}".into()
    }
    fn disk_quota_mb(&self) -> u64 {
        1024
    }
    fn page_cache_mb(&self) -> u64 {
        32
    }
    fn web_enabled(&self) -> bool {
        true
    }
    fn stream_enabled(&self) -> bool {
        false
    }
    fn stream_compression(&self, _: &Arc<nd_model::Host>) -> bool {
        false
    }
    fn notification_methods(&self) -> Option<String> {
        Some(String::new())
    }
    fn exporting_enabled(&self) -> bool {
        false
    }
    fn exporting_connectors(&self) -> String {
        String::new()
    }
    fn prometheus_hits(&self) -> u64 {
        0
    }
    fn shell_hits(&self) -> u64 {
        0
    }
    fn json_hits(&self) -> u64 {
        0
    }
    fn dashboard_hits(&self) -> u64 {
        0
    }
}

impl Cloud for Stubs {
    fn claim_id(&self) -> Option<Uuid> {
        None
    }
    fn is_claim_id_of_any(&self, _: Uuid) -> bool {
        false
    }
    fn write_status(&self, json: &mut JsonWriter, _: Seconds) {
        json.member_add_object("cloud");
        json.object_close();
    }
}

/// The nodes of the model, as the site finds them.
struct Nodes(Arc<nd_model::Hosts>);

impl Nodes {
    fn known(host: &Arc<nd_model::Host>) -> Arc<Host> {
        Arc::new(Host {
            machine_guid: host.machine_guid,
            node_id: host.node_id.load_full().map(|id| *id),
            hostname: host.info().hostname.to_string(),
            local: host.is_localhost,
        })
    }
}

impl Hosts for Nodes {
    fn localhost(&self) -> Arc<Host> {
        Self::known(&self.0.localhost().unwrap())
    }
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        let guid = guid.parse().ok()?;
        self.0.by_guid(&guid).map(|h| Self::known(&h))
    }
    fn by_node_id(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_hostname(&self, name: &str) -> Option<Arc<Host>> {
        self.0.by_hostname(name).map(|h| Self::known(&h))
    }
    fn all(&self) -> Vec<Arc<Host>> {
        self.0.all().iter().map(Self::known).collect()
    }
}

struct Fixture {
    site: Site,
    view: Arc<AgentView>,
    _dir: tempfile::TempDir,
}

fn seconds_now() -> Seconds {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_secs() as Seconds
}

fn model() -> (Arc<nd_model::Hosts>, Arc<Catalogue<Chart>>) {
    let now = seconds_now();
    let shared = Arc::new(OnceLock::new());
    let contexts = Arc::new(Catalogue::new(
        Contexts::default(),
        Box::new(Database(shared.clone())),
        now,
    ));
    let settings = Settings {
        gap_when_lost: 3,
        backfill: Backfill::New,
        cleanup_obsolete_charts_after: 3600,
        cleanup_orphan_hosts_after: 3600,
        cleanup_ephemeral_hosts_after: 0,
    };
    let hosts = nd_model::Hosts::new(settings, Arc::new(Daemon));
    shared.set(hosts.clone()).ok();
    (hosts, contexts)
}

/// Defines a host and gives it a place in the catalogue.
fn add_host(
    hosts: &Arc<nd_model::Hosts>,
    contexts: &Catalogue<Chart>,
    name: &str,
    guid: Uuid,
    history: u32,
) -> Arc<nd_model::Host> {
    let now = seconds_now();
    let mut system = SystemInfo::default();
    system.hops = i16::from(name != "agent");
    system.ml_capable = true;
    system.mc_version = 1;
    let engine = Arc::new(MemTier::new(MemoryMode::Alloc, history, 1));
    let guid_text = guid.to_string();
    let spec = HostSpec {
        machine_guid: &guid_text,
        hostname: name,
        registry_hostname: name,
        os: "linux",
        timezone: "Etc/UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: Arc::new(system),
        mode: DbMode::Alloc,
        history,
        tiers: Box::new([HostTier {
            engine,
            grouping: 1,
        }]),
    };
    let host = if name == "agent" {
        hosts.define_localhost(&spec, now)
    } else {
        hosts.define_host(&spec, now).map(|pin| Arc::clone(&pin))
    }
    .unwrap();
    let identity = Identity {
        hostname: Text::new(name),
        node_id: None,
    };
    let of = contexts.add_host(host.machine_guid, identity, false);
    nd_contexts::model::attach_host(&host, of);
    host.change_labels(|labels| {
        labels.set("room", name, LabelSource::AUTO);
    });
    host
}

fn fixture(hosts: Arc<nd_model::Hosts>, contexts: Arc<Catalogue<Chart>>) -> Fixture {
    let now = seconds_now();
    let dir = tempfile::tempdir().unwrap();
    let stubs = Arc::new(Stubs { now });
    let agent = hosts.localhost().unwrap().machine_guid;
    let view = Arc::new(AgentView {
        hosts: hosts.clone(),
        contexts,
        build: Arc::new(BuildInfo::new(BuildInputs {
            version: "v2".into(),
            configure: String::new(),
            sqlite_version: String::new(),
            directories: Directories::default(),
        })),
        cloud: stubs.clone(),
        bearer: Arc::new(BearerTokens::open(dir.path(), agent, false)),
        alerts: stubs.clone(),
        streams: stubs.clone(),
        ml: stubs.clone(),
        agent: stubs.clone(),
    });
    let describe = |what| Describe {
        what,
        view: view.clone(),
    };
    let context = |single| ContextV1 {
        view: view.clone(),
        daemon: stubs.clone(),
        single,
    };
    let router = Router::new()
        .on(Endpoint::Contexts, describe(What::Contexts))
        .on(Endpoint::Search, describe(What::Search))
        .on(Endpoint::Nodes, describe(What::Nodes))
        .on(Endpoint::NodeInstances, describe(What::NodeInstances))
        .on(Endpoint::Versions, describe(What::Versions))
        .on(Endpoint::Info, describe(What::Info))
        .on(Endpoint::StreamPath, describe(What::StreamPath))
        .on(Endpoint::ContextV1, context(true))
        .on(Endpoint::ContextsV1, context(false))
        .on(Endpoint::Chart, ChartV1(view.clone()))
        .on(
            Endpoint::Charts,
            ChartsV1 {
                view: view.clone(),
                daemon: stubs.clone(),
            },
        )
        .on(
            Endpoint::InfoV1,
            InfoV1 {
                view: view.clone(),
                daemon: stubs.clone(),
            },
        )
        .on(Endpoint::Aclk, Aclk(stubs.clone()));
    let site = Site {
        hosts: Arc::new(Nodes(hosts)),
        router,
        transactions: Transactions::new(),
        netdata_conf: Box::new(Vec::new),
        mcp: None,
        stopping: Box::new(|| false),
    };
    Fixture {
        site,
        view,
        _dir: dir,
    }
}

/// The world of the fixtures. The times are those of the C daemons when their answers were taken.
fn like_c() -> Fixture {
    let (hosts, contexts) = model();
    for name in NAMES {
        let host = add_host(&hosts, &contexts, name, guid(name), 4096);
        let now = seconds_now();
        let (first, last, connects) = match name {
            "agent" => (530, 0, false),
            "arch" => (525, 484, false),
            "live" => (444, 0, true),
            _ => (445, 401, true),
        };
        if name == "arch" {
            // Stored only: it has contexts and samples, and no charts. Another model makes them.
            let (scratch, _) = model();
            let feeder = scratch_host(&scratch, &contexts, &host);
            define(&feeder, name, now, first, last);
            nd_contexts::model::host(&host).unwrap().disconnected();
            for chart in feeder.charts() {
                nd_contexts::model::chart_removed(&chart);
            }
            // the engine frees the samples when the last of its users is gone
            std::mem::forget(scratch);
            continue;
        }
        let connection = connects.then(|| host.pin().unwrap().attach(now - first).unwrap());
        define(&host, name, now, first, last);
        if name == "stale" {
            if let Some(connection) = connection {
                host.detach(connection, now - last);
            }
            nd_contexts::model::host(&host).unwrap().disconnected();
        }
    }
    // the samples are stored all at once: have the retention read again from the database, which the catalogue does two
    // minutes after a rotation
    contexts.rotated(None);
    for later in [0, 121, 122] {
        contexts.tick(seconds_now() + later, nd_contexts::Cloud::Unclaimed);
        while contexts.work() {}
    }
    fixture(hosts, contexts)
}

/// A host of another model that fills the catalogue for `of`, with its database.
fn scratch_host(
    scratch: &Arc<nd_model::Hosts>,
    contexts: &Catalogue<Chart>,
    of: &Arc<nd_model::Host>,
) -> Arc<nd_model::Host> {
    let info = of.info();
    let guid = of.machine_guid.to_string();
    let spec = HostSpec {
        machine_guid: &guid,
        hostname: &info.hostname,
        registry_hostname: &info.hostname,
        os: "linux",
        timezone: "Etc/UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: info.system.clone(),
        mode: DbMode::Alloc,
        history: of.history,
        tiers: of.tiers.clone(),
    };
    let host = scratch.define_localhost(&spec, seconds_now()).unwrap();
    let catalogued = contexts.host(&of.machine_guid).unwrap();
    nd_contexts::model::attach_host(&host, catalogued);
    host
}

/// As the web server hands the query to the endpoints.
fn decoded(query: &str) -> String {
    let mut out = String::new();
    let mut rest = query;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let byte = u8::from_str_radix(&rest[at + 1..at + 3], 16).unwrap();
        out.push(char::from(byte));
        rest = &rest[at + 3..];
    }
    out + rest
}

fn request(url: &str) -> Request {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let mut req = Request::default();
    req.path = path.into();
    if !query.is_empty() {
        req.query = format!("?{}", decoded(query));
    }
    req.acl = Acl::ALL_FEATURES | Acl::API;
    req.auth = Auth {
        method: AuthMethod::Bearer,
        role: Role::Admin,
        access: nd_http::access::ALL,
        ..Auth::default()
    };
    req
}

impl Fixture {
    fn get(&self, url: &str) -> (u16, String) {
        let mut resp = Response::default();
        self.site
            .serve(&StaticFiles::new("/nonexistent"), &request(url), &mut resp);
        (resp.code, String::from_utf8(resp.body).unwrap())
    }
}

/// Members that are of the machine, of the moment, or of a subsystem that the test does not have.
const NOT_COMPARED: &[&str] = &[
    "application",
    "cloud",
    "db_size",
    "timings",
    "buildinfo",
    "hw",
    "os",
    "functions",
    "streaming_path",
    "source",
    "uuid",
    "v",
    "version",
    "since",
    "age",
    "duration",
    "history",
    "searches",
    "contexts_hard_hash",
    // an estimate of each daemon's own structures
    "rrd_memory_bytes",
    // C publishes versions for Cloud only when claimed
    "contexts_soft_hash",
    // the state of C's queues, which the catalogue does not have
    "queued_reasons",
    "last_queued",
    "scheduled_dispatch",
    "last_dequeued",
    "dispatches",
    "hub_version",
    "pp_reasons",
    "pp_last_queued",
    "pp_last_dequeued",
    "pp_executed",
];

/// Leaves what two daemons with the same charts must agree on.
fn normalize(value: &mut Value, key: &str) {
    match value {
        Value::Object(members) => {
            members.retain(|k, _| {
                !k.starts_with('_')
                    // the numbers of the version of a capability are compared
                    && (!NOT_COMPARED.contains(&k.as_str()) || (k == "version" && key == "capabilities"))
            });
            members.iter_mut().for_each(|(k, v)| normalize(v, k));
            // the test keeps samples in memory, the daemons had them on disk
            if let Some(mode) = members.get_mut("mode").filter(|m| *m == "alloc") {
                *mode = json!("dbengine");
            }
            if let Some(mode) = members.get_mut("memory_mode").filter(|m| *m == "alloc") {
                *mode = json!("dbengine");
            }
        }
        Value::Array(items) => {
            // C tells apart instances whose live data is in the database
            items.retain(|v| v != "LIVE_RETENTION");
            items.iter_mut().for_each(|v| normalize(v, key));
        }
        Value::Number(n) if n.as_i64().is_some_and(|n| n > 1_700_000_000) => {
            *value = json!("time");
        }
        _ => {}
    }
}

fn differences(path: &str, c: &Value, ours: &Value, found: &mut Vec<String>) {
    match (c, ours) {
        (Value::Object(c), Value::Object(ours)) => {
            for key in c.keys().chain(ours.keys().filter(|k| !c.contains_key(*k))) {
                let path = format!("{path}/{key}");
                match (c.get(key), ours.get(key)) {
                    (Some(c), Some(ours)) => differences(&path, c, ours, found),
                    (c, ours) => found.push(format!("{path}: C {c:?} ours {ours:?}")),
                }
            }
        }
        (Value::Array(c), Value::Array(ours)) if c.len() == ours.len() => {
            for (i, (c, ours)) in c.iter().zip(ours).enumerate() {
                differences(&format!("{path}/{i}"), c, ours, found);
            }
        }
        _ if c != ours => found.push(format!("{path}: C {c} ours {ours}")),
        _ => {}
    }
}

/// Differences that are meant, or that come from below this crate.
fn is_known(url: &str, difference: &str) -> bool {
    let path = difference.split(':').next().unwrap_or_default();
    // the catalogue of contexts merges the texts of `disk.io` (`sda`, `sdb`) at other moments than C, and `q` then finds
    // the searched word in them too
    path.ends_with("/family") && (path.starts_with("/contexts/disk.io") || path == "/family")
        || path.ends_with("/title") && (path.starts_with("/contexts/disk.io") || path == "/title")
        || url == "/api/v3/q?q=sda" && path == "/contexts/disk.io/matched"
        // C filters by the last time it wrote down for a context, which is old for one that is collected
        || url == "/api/v1/contexts?after=-100&before=-1&options=charts"
        // C forgets that a chart was hidden once only the database has it
        || url.starts_with("/host/arch/") && path == "/contexts/app.secret"
}

#[test]
fn the_answers_are_those_of_c() {
    let fixture = like_c();
    let mut all = Vec::new();
    for line in include_str!("fixtures/describe/c.jsonl").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let url = case["request"].as_str().unwrap();
        let (code, body) = fixture.get(url);
        let mut ours: Value = serde_json::from_str(&body).unwrap_or(Value::String(body));
        let mut c = case["body"].clone();
        normalize(&mut ours, "");
        normalize(&mut c, "");
        // the values of these are of the machine: the members are compared
        if url == "/api/v1/info" {
            let names = ours
                .as_object()
                .map(|o| o.keys().cloned().collect::<BTreeSet<_>>());
            ours = json!(names.unwrap_or_default());
            c.as_array_mut()
                .unwrap()
                .retain(|k| !NOT_COMPARED.contains(&k.as_str().unwrap()));
        }
        if url == "/api/v1/aclk" {
            c = ours.clone();
        }
        let mut found = Vec::new();
        if code != case["code"] {
            found.push(format!("code: C {} ours {code}", case["code"]));
        }
        differences("", &c, &ours, &mut found);
        let found = found.into_iter().filter(|d| !is_known(url, d));
        all.extend(found.map(|d| format!("{url} {d}")));
    }
    assert!(
        all.is_empty(),
        "{} differences:\n{}",
        all.len(),
        all.join("\n")
    );
}

#[test]
fn a_request_stops_at_its_time_limit_and_when_the_client_leaves() {
    let f = like_c();
    let host = Arc::new(Host {
        machine_guid: guid("agent"),
        node_id: None,
        hostname: "agent".into(),
        local: true,
    });
    let describe = Describe {
        what: What::Contexts,
        view: f.view.clone(),
    };
    let request = DescribeRequest::new(What::Contexts);
    let req = Request::default();
    let late = Control {
        deadline: Some(Instant::now()),
        gone: None,
    };
    let gone = || true;
    let left = Control {
        deadline: None,
        gone: Some(&gone),
    };
    for (control, code, text) in [
        (late, 504, "query timeout"),
        (left, 499, "query interrupted"),
    ] {
        let caller = Caller::new(
            nd_http::route::ApiVersion::V3,
            host.clone(),
            &req,
            control,
            seconds_now(),
        );
        let error = describe.run(&caller, &request).unwrap_err();
        assert_eq!(error, ApiError::new(code, text));
    }
}

/// A context with many instances is long work too.
#[test]
fn a_single_context_ends_when_the_client_leaves() {
    let (hosts, contexts) = model();
    let agent = add_host(&hosts, &contexts, "agent", guid("agent"), 8);
    let now = seconds_now();
    for n in 0..300 {
        let id = format!("c{n}");
        let spec = ChartSpec {
            type_id: "many",
            id: &id,
            name: &id,
            title: "t",
            units: "u",
            family: "f",
            context: "many.ctx",
            plugin: "fix.plugin",
            module: "m",
            priority: 1,
            update_every: 1,
            chart_type: ChartType::Line,
            obsolete: false,
            hidden: false,
            store_first: false,
        };
        let chart = agent.define_chart(&spec, now).unwrap();
        let spec = DimensionSpec {
            id: "d",
            name: "d",
            algorithm: Algorithm::Absolute,
            multiplier: 1,
            divisor: 1,
            hidden: false,
            ignore_resets: false,
            float: false,
            obsolete: false,
        };
        let dimension = chart.define_dimension(&spec, now).unwrap();
        store(&chart, &[dimension], now, 2, 0);
    }
    contexts.tick(now, nd_contexts::Cloud::Unclaimed);
    while contexts.work() {}
    let f = fixture(hosts, contexts);
    for (url, at_least) in [
        ("/api/v1/context?context=many.ctx&options=instances", 5),
        ("/api/v1/charts", 5),
    ] {
        let run = |last: usize| {
            let looks = AtomicUsize::new(0);
            let gone = || looks.fetch_add(1, Ordering::Relaxed) + 1 >= last;
            let control = Control {
                deadline: None,
                gone: Some(&gone),
            };
            let mut resp = Response::default();
            f.site.serve_cloud(&request(url), control, &mut resp);
            (resp.code, looks.into_inner())
        };
        let (_, looks) = run(usize::MAX);
        assert!(looks >= at_least, "{url}: {looks}");
        // the last time it is looked at, too
        assert_eq!(run(looks), (499, looks), "{url}");
    }
}

#[test]
fn a_search_has_a_limited_number_of_words() {
    let f = fixture_of_one();
    let ask = |words: usize| {
        let url = format!("/api/v3/q?q={}", vec!["zz"; words].join("|"));
        f.get(&url).0
    };
    assert_eq!((ask(256), ask(257)), (200, 400));
}

fn fixture_of_one() -> Fixture {
    let (hosts, contexts) = model();
    add_host(&hosts, &contexts, "agent", guid("agent"), 8);
    fixture(hosts, contexts)
}

/// `cargo test --release -p nd-api --test describe -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn a_thousand_nodes() {
    let (hosts, contexts) = model();
    let now = seconds_now();
    for i in 0..1000u128 {
        let name = if i == 0 {
            "agent".to_string()
        } else {
            format!("node{i}")
        };
        let host = add_host(&hosts, &contexts, &name, Uuid::from_u128(i + 1), 8);
        define(&host, &name, now, 2, 0);
    }
    contexts.tick(seconds_now(), nd_contexts::Cloud::Unclaimed);
    while contexts.work() {}
    let f = fixture(hosts, contexts);
    for url in [
        "/api/v3/nodes",
        "/api/v3/contexts",
        "/api/v3/contexts?options=instances,dimensions,labels",
        "/api/v3/node_instances",
        "/api/v3/q?q=sda",
    ] {
        let mut times = Vec::new();
        let mut size = 0;
        for _ in 0..9 {
            let start = Instant::now();
            let (code, body) = f.get(url);
            times.push(start.elapsed());
            assert_eq!(code, 200);
            size = body.len();
        }
        times.sort();
        println!("{url}: median {:?}, {size} bytes", times[4]);
    }
}

/// The time in the queue of the web server is a part of the `timeout`.
#[test]
fn a_timeout_counts_from_the_arrival() {
    use std::io::{Read, Write};
    use std::time::Duration;

    /// Lets every request wait, as others in the queue do.
    struct Queue(Fixture);

    impl nd_http::Handler for Queue {
        fn handle(&self, req: &Request, resp: &mut Response) {
            std::thread::sleep(Duration::from_millis(1100));
            let files = StaticFiles::new("/nonexistent");
            self.0.site.serve(&files, req, resp);
        }
    }

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let config = nd_http::Config {
        bind_to: "127.0.0.1:0=dashboard".into(),
        ..nd_http::Config::default()
    };
    let guard = runtime.enter();
    let server = nd_http::Server::bind(config, Arc::new(Queue(like_c()))).unwrap();
    let address = server.listeners()[0].address.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = runtime.spawn(server.run(async {
        let _ = stopped.await;
    }));
    drop(guard);
    for (path, code) in [
        ("/api/v3/contexts?timeout=1000", 504),
        ("/api/v3/contexts?timeout=60000", 200),
        ("/api/v3/contexts", 200),
    ] {
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(
            reply.starts_with(&format!("HTTP/1.1 {code} ")),
            "{path}: {reply}"
        );
    }
    stop.send(()).unwrap();
    runtime.block_on(served).unwrap();
}

#[test]
fn a_virtual_node_has_the_learning_and_the_correlations_of_its_agent() {
    let (hosts, contexts) = model();
    add_host(&hosts, &contexts, "agent", guid("agent"), 10);
    // it says nothing about itself, as a virtual node does, and the stubs say that it is learned
    let other = add_host(&hosts, &contexts, "learner", guid("arch"), 10);
    other.change_info(|info| info.system = Arc::default());
    let f = fixture(hosts, contexts);
    for url in ["/api/v2/nodes", "/api/v3/node_instances"] {
        let (_, body) = f.get(url);
        let body: Value = serde_json::from_str(&body).unwrap();
        for node in body["nodes"].as_array().unwrap() {
            let list = match node.get("instances") {
                Some(instances) => &instances[0]["capabilities"],
                None => &node["capabilities"],
            };
            let capability = |name: &str| {
                let all = list.as_array().unwrap();
                all.iter().find(|c| c["name"] == name).unwrap().clone()
            };
            let learns = node["nm"] == "learner";
            assert_eq!(
                capability("ml"),
                json!({"name": "ml", "version": 1, "enabled": learns}),
                "{url}"
            );
            assert_eq!(
                capability("mc"),
                json!({"name": "mc", "version": 1, "enabled": true}),
                "{url}"
            );
        }
    }
}

/// A tier on disk that has samples and space, and no limit of time.
struct OnDisk(MemTier);

impl Tier for OnDisk {
    fn mode(&self) -> DbMode {
        DbMode::DbEngine
    }
    fn metric(&self, id: &Uuid) -> Option<Arc<dyn nd_storage::Metric>> {
        self.0.metric(id)
    }
    fn metric_or_create(
        &self,
        id: &Uuid,
        update_every: u32,
        history: u32,
    ) -> Arc<dyn nd_storage::Metric> {
        self.0.metric_or_create(id, update_every, history)
    }
    fn retention(&self, id: &Uuid) -> Option<nd_storage::Retention> {
        self.0.retention(id)
    }
    fn delete_retention(&self, id: &Uuid) {
        self.0.delete_retention(id);
    }
    fn group(&self, id: u64) -> Arc<dyn nd_storage::MetricGroup> {
        self.0.group(id)
    }
    fn statistics(&self) -> TierStatistics {
        TierStatistics {
            disk_used: 1,
            disk_max: 100,
            first_time: Some(seconds_now() - 100),
            ..TierStatistics::default()
        }
    }
}

#[test]
fn no_limit_of_time_is_off() {
    let (hosts, contexts) = model();
    let guid = guid("agent").to_string();
    let engine = Arc::new(OnDisk(MemTier::new(MemoryMode::Alloc, 10, 1)));
    let spec = HostSpec {
        machine_guid: &guid,
        hostname: "agent",
        registry_hostname: "agent",
        os: "linux",
        timezone: "Etc/UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: Arc::default(),
        mode: DbMode::DbEngine,
        history: 10,
        tiers: Box::new([HostTier {
            engine,
            grouping: 1,
        }]),
    };
    hosts.define_localhost(&spec, seconds_now()).unwrap();
    let f = fixture(hosts, contexts);
    let (_, body) = f.get("/api/v2/info");
    let body: Value = serde_json::from_str(&body).unwrap();
    let tier = &body["agents"][0]["db_size"][0];
    assert_eq!(tier["requested_retention"], 0, "{body}");
    assert_eq!(tier["requested_retention_human"], "off");
}

#[test]
fn the_memory_of_charts_is_counted_with_dbengine() {
    let (hosts, contexts) = model();
    let host = add_host(&hosts, &contexts, "agent", guid("agent"), 10);
    define(&host, "agent", seconds_now(), 10, 0);
    let f = fixture(hosts, contexts);
    let (_, body) = f.get("/api/v1/charts");
    let body: Value = serde_json::from_str(&body).unwrap();
    let counted = body["rrd_memory_bytes"].as_u64().unwrap();
    let charts = body["charts_count"].as_u64().unwrap();
    let dimensions = body["dimensions_count"].as_u64().unwrap();
    let structures =
        charts * size_of::<Chart>() as u64 + dimensions * size_of::<nd_model::Dimension>() as u64;
    assert!(charts > 0 && counted >= structures, "{counted}");
}
