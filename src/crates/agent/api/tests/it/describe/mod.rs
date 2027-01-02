// SPDX-License-Identifier: GPL-3.0-or-later
//! Nodes, contexts and charts, described. `recorded.rs` compares with the C daemon.
//! The nodes and charts here are those of its recording: an agent with a child that is connected, one that left and one
//! that is only stored. A `fix.plugin` made the charts of each, with the names that `define` repeats here.

mod limits;
mod recorded;
mod values;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nd_api::endpoints::*;
use nd_api::*;
use nd_base::{Algorithm, ChartType, Seconds, SnFlags};
use nd_contexts::Catalogue;
use nd_http::{Auth, AuthMethod, Request, Response, Role, StaticFiles};
use nd_model::collect::{Anomalies, Now};
use nd_model::{Chart, ChartSpec, Collected, Dimension, DimensionSpec, HostSpec, LabelSource};
use nd_model_test::{World, host_spec, memory};
use nd_system_info::{BuildInfo, BuildInputs, Directories, SystemInfo};
use nd_text::JsonWriter;
use uuid::Uuid;

use crate::support::{self, ModelNodes};

pub const NAMES: [&str; 4] = ["agent", "arch", "live", "stale"];

pub fn guid(name: &str) -> Uuid {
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
pub fn define(host: &Arc<nd_model::Host>, name: &str, now: Seconds, first: Seconds, last: Seconds) {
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
pub fn store(
    chart: &Arc<Chart>,
    dims: &[Arc<Dimension>],
    now: Seconds,
    first: Seconds,
    last: Seconds,
) {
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

/// What the site asks of the parts of the daemon that are not the model: answers as the recorded agent had them.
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

pub struct Fixture {
    pub site: Site,
    pub view: Arc<AgentView>,
    _dir: tempfile::TempDir,
}

pub fn seconds_now() -> Seconds {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_secs() as Seconds
}

pub fn model() -> (Arc<nd_model::Hosts>, Arc<Catalogue<Chart>>) {
    let World { hosts, contexts } = World::new(seconds_now());
    (hosts, contexts)
}

/// Defines a host, which gets a place in the catalogue by itself.
pub fn add_host(
    hosts: &Arc<nd_model::Hosts>,
    name: &str,
    guid: Uuid,
    history: u32,
) -> Arc<nd_model::Host> {
    let now = seconds_now();
    let mut system = SystemInfo::default();
    system.hops = i16::from(name != "agent");
    system.ml_capable = true;
    system.mc_version = 1;
    let guid_text = guid.to_string();
    let spec = HostSpec {
        timezone: "Etc/UTC",
        system: Arc::new(system),
        history,
        tiers: memory(history),
        ..host_spec(&guid_text, name)
    };
    let host = if name == "agent" {
        hosts.define_localhost(&spec, now)
    } else {
        hosts.define_host(&spec, now).map(|pin| Arc::clone(&pin))
    }
    .unwrap();
    host.change_labels(|labels| {
        labels.set("room", name, LabelSource::AUTO);
    });
    host
}

pub fn fixture(hosts: Arc<nd_model::Hosts>, contexts: Arc<Catalogue<Chart>>) -> Fixture {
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
    let site = support::site(ModelNodes(hosts), router);
    Fixture {
        site,
        view,
        _dir: dir,
    }
}

/// An administrator who asks for `url`.
pub fn request(url: &str) -> Request {
    let mut req = support::request(url);
    req.query = support::decoded(&req.query);
    req.auth = Auth {
        method: AuthMethod::Bearer,
        role: Role::Admin,
        access: nd_http::access::ALL,
        ..Auth::default()
    };
    req
}

impl Fixture {
    pub fn get(&self, url: &str) -> (u16, String) {
        let mut resp = Response::default();
        self.site
            .serve(&StaticFiles::new("/nonexistent"), &request(url), &mut resp);
        (resp.code, String::from_utf8(resp.body).unwrap())
    }
}
