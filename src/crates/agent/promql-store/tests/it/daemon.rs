// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon for the tests: the model, the contexts and the engines, wired as `netdatad` has to wire them, with a metadata
//! database in memory.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, Weak},
};

use nd_base::{Algorithm, ChartType, DbMode, Seconds, SnFlags};
use nd_contexts::{
    Backend, ChartRow, ContextRecord, DimensionRow, Identity, Settings as ContextSettings, Span,
    Stored, Unreadable,
};
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{
    Chart, ChartSpec, Collected, Dimension, DimensionSpec, Hooks, Host, HostSpec, HostTier, Hosts,
    LabelSource, Labels, Settings,
    collect::{Anomalies, Now},
};
use nd_model_test::host_spec;
use nd_promql::{Api, Endpoint, Method, Request, Settings as QuerySettings};
use nd_promql_store::{Contexts, Samples};
use serde_json::Value;
use uuid::Uuid;

pub type Catalogue = nd_contexts::Catalogue<Chart>;

/// What the metadata database has of a chart.
#[derive(Clone)]
pub struct ChartMeta {
    pub host: Uuid,
    pub uuid: Uuid,
    pub id: String,
    pub name: String,
    pub context: String,
    pub title: String,
    pub units: String,
    pub family: String,
    pub update_every: u32,
    pub labels: Labels,
    pub dimensions: Vec<(Uuid, String, String, Algorithm, bool)>,
}

#[derive(Default)]
pub struct Meta {
    pub charts: Mutex<Vec<ChartMeta>>,
    hosts: OnceLock<Weak<Hosts>>,
}

struct Database(Arc<Meta>);

impl Database {
    fn charts(&self, host: &Uuid) -> Vec<ChartMeta> {
        let charts = self.0.charts.lock().unwrap();
        charts.iter().filter(|c| c.host == *host).cloned().collect()
    }
}

impl Backend for Database {
    fn read_contexts(&self, _: &Uuid, _: &mut dyn FnMut(ContextRecord)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_charts(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(ChartRow<'_>),
    ) -> Result<(), Unreadable> {
        for chart in self.charts(host) {
            row(ChartRow {
                uuid: chart.uuid,
                id: &chart.id,
                name: Some(&chart.name),
                context: &chart.context,
                title: &chart.title,
                units: &chart.units,
                family: &chart.family,
                chart_type: ChartType::Line,
                priority: 100,
                update_every: chart.update_every.into(),
            });
        }
        Ok(())
    }
    fn read_dimensions(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        let mut rowid = 0;
        for chart in self.charts(host) {
            for (uuid, id, name, algorithm, hidden) in &chart.dimensions {
                rowid += 1;
                row(DimensionRow {
                    uuid: *uuid,
                    chart: &chart.id,
                    chart_uuid: chart.uuid,
                    context: &chart.context,
                    id,
                    name,
                    algorithm: *algorithm,
                    hidden: *hidden,
                    rowid,
                });
            }
        }
        Ok(())
    }
    fn read_labels(&self, uuid: &Uuid) -> Result<Labels, Unreadable> {
        let charts = self.0.charts.lock().unwrap();
        // As a query of the database, a chart without rows has no labels.
        let chart = charts.iter().find(|c| c.uuid == *uuid);
        Ok(chart.map(|c| c.labels.clone()).unwrap_or_default())
    }
    fn stored(&self, host: &Uuid, metric: &Uuid) -> Option<Stored> {
        let host = self.0.hosts.get()?.upgrade()?.by_guid(host)?;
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

/// Tells the contexts what the model does.
struct Wiring(Arc<Catalogue>);

impl Hooks for Wiring {
    fn host_changed(&self, host: &Arc<Host>) {
        if nd_contexts::model::host(host).is_none() {
            let identity = identity(host);
            let contexts = self.0.add_host(host.machine_guid, identity, true);
            nd_contexts::model::attach_host(host, contexts);
        }
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        nd_contexts::model::chart_changed(chart);
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        nd_contexts::model::chart_removed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        nd_contexts::model::dimension_changed(chart, dimension);
    }
    fn dimension_removed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>, _: bool) {
        nd_contexts::model::dimension_removed(chart, dimension);
    }
    fn collect_stored(&self, chart: &Chart, dimensions: &mut dyn Iterator<Item = &Dimension>) {
        nd_contexts::model::collect_stored(chart, dimensions);
    }
}

fn identity(host: &Host) -> Identity {
    Identity {
        hostname: host.info().hostname.clone(),
        node_id: None,
    }
}

pub struct Daemon {
    pub hosts: Arc<Hosts>,
    pub contexts: Arc<Catalogue>,
    pub engine: Arc<Engine>,
    /// Whether PromQL is given the engine.
    pub with_disk: bool,
    pub meta: Arc<Meta>,
    pub directory: PathBuf,
}

pub fn engine(directory: &std::path::Path) -> Arc<Engine> {
    std::fs::create_dir_all(directory).unwrap();
    let tier = TierConfig::default();
    let mut config = EngineConfig::new(directory, vec![tier; 3]);
    config.direct_io = false;
    config.reader_threads = 2;
    Arc::new(Engine::open(config).unwrap())
}

impl Daemon {
    pub fn new(directory: PathBuf, meta: Arc<Meta>, now: Seconds) -> Self {
        let backend = Box::new(Database(meta.clone()));
        let contexts = Arc::new(Catalogue::new(ContextSettings::default(), backend, now));
        let hosts = Hosts::new(Settings::default(), Arc::new(Wiring(contexts.clone())));
        // A new daemon has a new set of hosts.
        let engine = engine(&directory);
        let meta = match meta.hosts.set(Arc::downgrade(&hosts)) {
            Ok(()) => meta,
            Err(_) => unreachable!("one daemon for each metadata database"),
        };
        Self {
            hosts,
            contexts,
            engine,
            with_disk: true,
            meta,
            directory,
        }
    }

    pub fn catalogue(&self) -> Contexts {
        Contexts::new(self.hosts.clone(), self.contexts.clone())
    }

    pub fn samples(&self) -> Samples {
        let engine = self.with_disk.then(|| self.engine.clone());
        Samples::new(self.hosts.clone(), engine)
    }

    fn tiers(&self, mode: DbMode) -> Box<[HostTier]> {
        let tier = |number, grouping| HostTier {
            engine: self.engine.tier(number).unwrap(),
            grouping,
        };
        let finest = match mode {
            DbMode::DbEngine => tier(0, 1),
            mode => {
                let mode = match mode {
                    DbMode::Ram => MemoryMode::Ram,
                    DbMode::Alloc => MemoryMode::Alloc,
                    _ => MemoryMode::None,
                };
                HostTier {
                    engine: Arc::new(MemTier::new(mode, 4096, 1)),
                    grouping: 1,
                }
            }
        };
        Box::new([finest, tier(1, 60), tier(2, 3600)])
    }

    pub fn spec<'a>(&self, guid: &'a str, hostname: &'a str, mode: DbMode) -> HostSpec<'a> {
        HostSpec {
            program_name: "fixture",
            program_version: "1.0",
            mode,
            history: 4096,
            tiers: self.tiers(mode),
            ..host_spec(guid, hostname)
        }
    }

    pub fn host(&self, guid: &str, hostname: &str, mode: DbMode, now: Seconds) -> Arc<Host> {
        let spec = self.spec(guid, hostname, mode);
        let pin = self.hosts.define_host(&spec, now).unwrap();
        pin.clone()
    }

    pub fn tick(&self, now: Seconds) {
        self.contexts.tick(now, nd_contexts::Cloud::Unclaimed);
        while self.contexts.work() {}
    }

    /// Writes the charts of all hosts to the metadata database.
    fn remember(&self) {
        let mut charts = self.meta.charts.lock().unwrap();
        for host in self.hosts.all() {
            for chart in host.charts() {
                let info = chart.info();
                let all = chart.dimensions();
                let dimensions = all.iter().map(|d| {
                    let info = d.info();
                    let name = info.name.to_string();
                    (d.uuid, d.id.to_string(), name, info.algorithm, info.hidden)
                });
                charts.push(ChartMeta {
                    host: host.machine_guid,
                    uuid: chart.uuid,
                    id: chart.id.to_string(),
                    name: info.name.to_string(),
                    context: info.context.to_string(),
                    title: info.title.to_string(),
                    units: info.units.to_string(),
                    family: info.family.to_string(),
                    update_every: chart.update_every(),
                    labels: Labels::clone(&chart.labels()),
                    dimensions: dimensions.collect(),
                });
            }
        }
    }

    /// Stores everything and ends, as a daemon that stops. The next one finds the hosts in its database.
    pub fn restart(self, now: Seconds) -> Self {
        self.remember();
        let hosts: Vec<_> = self.hosts.all();
        for host in &hosts {
            for chart in host.charts() {
                chart.end_collection();
            }
        }
        let known: Vec<_> = hosts
            .iter()
            .map(|host| {
                (
                    host.machine_guid_text.to_string(),
                    host.info().hostname.to_string(),
                    Labels::clone(&host.labels()),
                )
            })
            .collect();
        drop(hosts);
        self.engine.shutdown();
        let directory = self.directory.clone();
        let meta = Arc::new(Meta {
            charts: Mutex::new(self.meta.charts.lock().unwrap().clone()),
            hosts: OnceLock::new(),
        });
        drop(self);
        let next = Self::new(directory, meta, now);
        for (guid, hostname, labels) in known {
            let spec = next.spec(&guid, &hostname, DbMode::DbEngine);
            let host = next
                .hosts
                .define_archived_host(&spec, labels, now, now)
                .unwrap();
            let contexts = next
                .contexts
                .add_host(host.machine_guid, identity(&host), true);
            nd_contexts::model::attach_host(&host, contexts);
        }
        while next.contexts.work() {}
        next
    }
}

/// One dimension with the values that it gets.
#[derive(Clone)]
pub struct DimensionData {
    pub id: String,
    pub name: String,
    pub algorithm: Algorithm,
    pub hidden: bool,
    /// One for each time of the chart; `None` is a gap.
    pub values: Vec<Option<f64>>,
    /// The times at which the counter began again.
    pub resets: Vec<Seconds>,
}

#[derive(Clone)]
pub struct ChartData {
    pub id: String,
    pub name: String,
    pub context: String,
    pub title: String,
    pub units: String,
    pub family: String,
    pub every: u32,
    pub labels: Vec<(String, String)>,
    pub obsolete: bool,
    pub times: Vec<Seconds>,
    pub dimensions: Vec<DimensionData>,
}

/// The chart and its dimensions, without samples.
pub fn define(
    host: &Arc<Host>,
    data: &ChartData,
    now: Seconds,
) -> (Arc<Chart>, Vec<Arc<Dimension>>) {
    let (type_id, id) = data.id.split_once('.').unwrap();
    let spec = ChartSpec {
        type_id,
        id,
        name: &data.name,
        title: &data.title,
        units: &data.units,
        family: &data.family,
        context: &data.context,
        plugin: "fixture.plugin",
        module: "mod",
        priority: 100,
        update_every: data.every,
        ..ChartSpec::default()
    };
    let chart = host.define_chart(&spec, now).unwrap();
    chart.change_labels(|labels| {
        for (name, value) in &data.labels {
            labels.set(name, value, LabelSource::AUTO);
        }
    });
    let dimensions = data.dimensions.iter().map(|d| {
        let spec = DimensionSpec {
            id: &d.id,
            name: &d.name,
            algorithm: d.algorithm,
            hidden: d.hidden,
            ..DimensionSpec::default()
        };
        chart.define_dimension(&spec, now).unwrap()
    });
    let dimensions = dimensions.collect();
    (chart, dimensions)
}

/// Stores the points `range` of a chart, as a child that interpolated them sends them. `arrived` is when, since boot.
pub fn feed(
    chart: &Arc<Chart>,
    dimensions: &[Arc<Dimension>],
    data: &ChartData,
    range: std::ops::Range<usize>,
    arrived: Seconds,
) {
    for at in range {
        let time = data.times[at];
        let now = Now {
            since_boot: arrived,
            ..Now::read()
        };
        let mut points = chart
            .begin_points(now, data.every, time, time, Anomalies::Child)
            .unwrap();
        for (dimension, d) in dimensions.iter().zip(&data.dimensions) {
            let value = d.values[at].unwrap_or(f64::NAN);
            let mut flags = SnFlags::NOT_ANOMALOUS;
            if d.resets.contains(&time) {
                flags = flags.with(SnFlags::RESET);
            }
            let collected = Collected::Float(d.values[at].unwrap_or_default());
            points.store(dimension, collected, value, flags).unwrap();
        }
        points.finish();
    }
}

/// The settings of the daemon; an alert rule has the window pages pinned.
pub fn settings(pin_window_pages: bool) -> QuerySettings {
    QuerySettings {
        lookback_ms: 300_000,
        subquery_step_ms: 60_000,
        experimental_functions: false,
        binary_fill_modifiers: false,
        extended_range_selectors: false,
        start_timestamps: false,
        delayed_name_removal: false,
        pin_window_pages,
    }
}

/// The status and body of a request of the API for the host `guid`.
pub fn ask(
    api: &Api<Contexts, Samples>,
    guid: &str,
    endpoint: Endpoint,
    url: &str,
) -> (u16, Value) {
    let response = api.handle(
        &Request {
            endpoint,
            method: Method::Get,
            url: url.as_bytes(),
            content_type: b"",
            body: b"",
            host: Some(guid.as_bytes()),
            tiers: 3,
            timeout: None,
        },
        None,
    );
    let body = serde_json::from_slice(&response.body).unwrap();
    (response.status, body)
}
