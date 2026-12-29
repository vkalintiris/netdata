// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon for tests of metric data: hosts, charts and samples of the model over the memory engine, their catalogue of
//! contexts, and the comparison of an answer with one of C.

use std::sync::{Arc, OnceLock};

use chrono::{DateTime, Local};
use nd_base::{Algorithm, ChartType, DbMode, SnFlags};
use nd_contexts::{
    Backend, Catalogue, ChartRow, ContextRecord, DimensionRow, Identity, Settings, Span, Stored,
    Unreadable, model,
};
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, Transport};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::collect::{Anomalies, Now};
use nd_model::{
    Backfill, Chart, ChartSpec, Collected, Dimension, DimensionSpec, Hooks, HostSpec, HostTier,
    LabelSource, Labels,
};
use nd_query::Smoothing;
use serde_json::Value;
use uuid::Uuid;

use crate::data::AlertInfo;
use crate::selection::{AlertValue, Health, QueryData};
use crate::transactions::Transactions;
use crate::{Caller, Control, Host, Hosts};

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

struct Healthy;

impl Health for Healthy {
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

struct Nodes(Vec<Arc<Host>>);

impl Hosts for Nodes {
    fn localhost(&self) -> Arc<Host> {
        self.0.first().cloned().unwrap_or_default()
    }
    fn by_guid(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_node_id(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_hostname(&self, hostname: &str) -> Option<Arc<Host>> {
        self.0.iter().find(|h| h.hostname == hostname).cloned()
    }
    fn all(&self) -> Vec<Arc<Host>> {
        self.0.clone()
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

pub(crate) struct World {
    pub data: Arc<QueryData>,
    nodes: Arc<Nodes>,
}

impl World {
    /// `spec` has `now`, `agent` and `hosts`; the first host may be the agent itself (`local`).
    pub fn new(spec: &Value) -> Self {
        let now = number(spec, "now");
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

        let agent = &spec["agent"];
        let children = list(spec, "hosts");
        let own = children.iter().find(|h| h["local"] == true);
        let (local, local_node) = define(own.unwrap_or(agent), true);
        let mut nodes = vec![local_node];
        for host in children {
            let defined = if host["local"] == true {
                local.clone()
            } else {
                let (defined, node) = define(host, false);
                nodes.push(node);
                defined
            };
            for chart in list(host, "charts") {
                add_chart(&defined, chart, now);
            }
        }
        catalogue.tick(now, nd_contexts::Cloud::Unclaimed);
        while catalogue.work() {}
        catalogue.tick(now + 1, nd_contexts::Cloud::Unclaimed);

        let nodes = Arc::new(Nodes(nodes));
        let data = Arc::new(QueryData {
            hosts,
            contexts: catalogue,
            agents: nodes.clone(),
            health: Arc::new(Healthy),
            smoothing: Smoothing::default(),
            max_cells: 20_000_000,
            threads: 2,
            nodes_version: Box::new(|| 1),
            transactions: Transactions::new(),
        });
        Self { data, nodes }
    }

    /// The node and the rest of a URL, which may start with `/host/NAME`.
    pub fn caller<'a>(&self, url: &'a str, now: i64, auth: &'a Auth) -> (Caller<'a>, &'a str) {
        let (host, url) = match url.strip_prefix("/host/") {
            Some(rest) => {
                let (name, url) = rest.split_at(rest.find('/').unwrap());
                (self.nodes.by_hostname(name).unwrap(), url)
            }
            None => (self.nodes.localhost(), url),
        };
        let version = match url.get(..8) {
            Some("/api/v1/") => ApiVersion::V1,
            Some("/api/v2/") => ApiVersion::V2,
            _ => ApiVersion::V3,
        };
        let caller = Caller {
            version,
            host,
            auth,
            acl: Acl::NONE,
            transport: Transport::Tcp,
            client_ip: "",
            forwarded_for: "",
            transaction: Uuid::nil(),
            now,
            control: Control::default(),
            room: Default::default(),
            can_wait: false,
            counter: None,
        };
        (caller, url)
    }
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

/// What changes from one daemon or moment to the next.
fn masked(path: &str, key: &str) -> bool {
    key == "ms"
        || key.ends_with("_ms")
        || matches!(key, "now" | "timings")
        || path.starts_with("/versions/")
        || path == "/db/last_entry"
}

/// Whether the two mean the same. Times that C wrote are of a machine in UTC.
pub(crate) fn differences(
    path: &str,
    ours: &Value,
    c: &Value,
    first_row: i64,
    out: &mut Vec<String>,
) {
    let key = path.rsplit('/').next().unwrap_or_default();
    if masked(path, key) {
        return;
    }
    match (ours, c) {
        (Value::Object(a), Value::Object(b)) => {
            let keys = |o: &serde_json::Map<String, Value>| {
                let mut keys = o.keys().cloned().collect::<Vec<_>>();
                keys.sort();
                keys
            };
            if keys(a) != keys(b) {
                out.push(format!("{path}: keys {:?} | {:?}", keys(a), keys(b)));
            }
            for (key, a) in a {
                if let Some(b) = b.get(key) {
                    differences(&format!("{path}/{key}"), a, b, first_row, out);
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            // C lists labels in the order they were set, the model by name
            let by_id = |list: &[Value]| {
                let mut list = list.to_vec();
                if key == "labels" {
                    list.sort_by_key(|l| l["id"].as_str().map(str::to_string));
                }
                list
            };
            let (a, b) = (by_id(a), by_id(b));
            for (i, (a, b)) in a.iter().zip(&b).enumerate() {
                differences(&format!("{path}/{i}"), a, b, first_row, out);
            }
        }
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            if (a - b).abs() > 2e-6 * a.abs().max(b.abs()).max(1.0) {
                out.push(format!("{path}: {a} | {b}"));
            }
        }
        (Value::String(a), Value::String(b)) if *a == local(b, first_row) => {}
        // C cuts it
        (Value::String(a), Value::String(b))
            if key == "id" && b.len() > 250 && a.starts_with(b.as_str()) => {}
        _ if ours == c => {}
        _ => out.push(format!("{path}: {ours} | {c}")),
    }
}

/// Text of C with the times of the rows from `first_row` on as this machine writes them.
pub(crate) fn local(text: &str, first_row: i64) -> String {
    (first_row..first_row + 4).fold(text.to_string(), |text, t| {
        let utc = DateTime::from_timestamp(t, 0).unwrap();
        let here = utc.with_timezone(&Local);
        ["%Y-%m-%d %H:%M:%S", "Date(%Y,%-m,%-d,%-H,%-M,%-S)"]
            .iter()
            .fold(text, |text, format| {
                text.replace(
                    &utc.format(format).to_string(),
                    &here.format(format).to_string(),
                )
            })
    })
}
