// SPDX-License-Identifier: GPL-3.0-or-later
//! Machine learning: `nd-ml`, with its models in `ml.db`.
//!
//! - Needs: `[ml]` with the profile, `ml.db`, the model with the samples of tier 0, and whether users query now: then
//!   nothing is trained.
//! - Gives: [`Ml`] to the hooks of the model, to the API and to [`pulse`](super::pulse).
//! - Runs: `Workers` has threads of its own, which train all the time. A thread adds up what the dimensions say each
//!   second, and makes the charts. Models of new dimensions are read in the background: collectors do not wait for a disk.
//! - Start: [`open`] before the model, [`start`] after all hosts are loaded.
//! - Stop: [`Step::MachineLearning`]: detection and the reader first, then the workers, which store the models that wait.
//!   `ml.db` closes in [`Step::Databases`].
//! - Without `ml.db` the models live only in memory.
//! - Streaming: a child is trained and judged while it is connected. Its models replace ours, and ours go to the parent.

mod store;

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use nd_api::endpoints::{MlFacts, MlMetrics, MlState};
use nd_base::{DbMode, Seconds};
use nd_collect::HostSink;
use nd_ml::wire::{MessageIds, encode_message};
use nd_ml::{
    Environment, Lookup, MlChart, MlConfig, MlDimension, MlHost, Model, ModelStore, Registry,
    Resolved, SampleSource, Target, Trainer, Workers,
};
use nd_model::{
    Chart, ChartFlags, ChartInfo, Dimension, DimensionFlags, Host, HostFlags, Hosts, IngestStatus,
    SlotId,
};
use nd_pulse::MlCharts;
use nd_storage::Metric;
use nd_text::JsonWriter;
use parking_lot::Mutex;
use uuid::Uuid;

use super::streaming::Streaming;
use crate::frame::Parts;
use crate::settings::{self, Settings};
use crate::shutdown::Step;
use crate::status::now_s;

/// How long `ml.db` may be in use by others when it is closed.
const CLOSE_PATIENCE: Duration = Duration::from_secs(5);
/// C looks for new dimensions with its metadata, as often.
const LOAD_EVERY: Duration = Duration::from_secs(5);
/// So many dimensions get their models before somebody looks whether the daemon stops.
const LOAD_AT_ONCE: usize = 500;

/// The state of a chart, in its slot.
struct OfChart {
    points: MlChart,
    /// Of the chart, for the hooks of its samples.
    update_every: AtomicU32,
}

/// The state of a dimension, in its slot. It has what each sample needs, so that the hooks look for nothing.
struct OfDimension {
    state: MlDimension,
    chart: Arc<OfChart>,
    host: Arc<MlHost>,
}

fn host_state(host: &Host) -> Option<Arc<MlHost>> {
    host.slots.get(SlotId::Ml)
}

/// What the trainer does with one dimension.
struct Found {
    of: Arc<OfDimension>,
    uuid: Uuid,
    update_every: u32,
    is_replicating: bool,
    samples: Arc<dyn Metric>,
    parent: Option<Parent>,
}

/// The way of a model to the parent.
struct Parent {
    streaming: Arc<Streaming>,
    host: Arc<Host>,
    chart: Arc<Chart>,
    dimension: Arc<Dimension>,
}

impl Target for Found {
    fn dimension(&self) -> &MlDimension {
        &self.of.state
    }
    fn host(&self) -> &MlHost {
        &self.of.host
    }
    fn uuid(&self) -> Uuid {
        self.uuid
    }
    fn update_every(&self) -> u32 {
        self.update_every
    }
    fn is_replicating(&self) -> bool {
        self.is_replicating
    }
    fn source(&self) -> &dyn SampleSource {
        &self.samples
    }
    fn stream(&self, model: &Model) -> bool {
        let Some(parent) = &self.parent else {
            return false;
        };
        let ids = MessageIds {
            machine_guid: &parent.host.machine_guid_text,
            chart: &parent.chart.id,
            dimension: &parent.dimension.id,
        };
        let is_connected = |sender: &nd_streaming::send::Sender| sender.sending(&parent.host).1;
        let sender = parent.streaming.sender();
        sender
            .filter(|sender| is_connected(sender))
            .is_some_and(|sender| {
                let message = encode_message(ids, model);
                sender.send_model(&parent.chart, &parent.dimension, message.as_bytes())
            })
    }
}

/// The dimensions of the model, for the trainer.
struct Dimensions {
    /// Queries of users that run now.
    queries: Arc<AtomicUsize>,
    streaming: Arc<OnceLock<Arc<Streaming>>>,
}

fn target(
    host: &Arc<Host>,
    chart: &Arc<Chart>,
    dimension: &Arc<Dimension>,
    streaming: Option<&Arc<Streaming>>,
) -> Option<Found> {
    Some(Found {
        of: dimension.slots.get(SlotId::Ml)?,
        uuid: dimension.uuid,
        update_every: chart.update_every(),
        is_replicating: chart.is_replicating(),
        samples: dimension.metrics.first()?.clone(),
        parent: streaming.map(|streaming| Parent {
            streaming: streaming.clone(),
            host: host.clone(),
            chart: chart.clone(),
            dimension: dimension.clone(),
        }),
    })
}

impl Registry for Dimensions {
    type Key = Weak<Dimension>;
    type Target = Found;

    fn resolve(&self, key: &Self::Key) -> Resolved<Found> {
        let Some(dimension) = key.upgrade() else {
            return Resolved::Gone;
        };
        let Some(chart) = dimension.chart.upgrade() else {
            return Resolved::Gone;
        };
        let Some(host) = chart.host.upgrade() else {
            return Resolved::Gone;
        };
        if dimension.flags().contains(DimensionFlags::REMOVED) {
            return Resolved::Gone;
        }
        let away = HostFlags::ORPHAN | HostFlags::ARCHIVED;
        if host.flags().intersects(away) || chart.flags().contains(ChartFlags::OBSOLETE) {
            return Resolved::Unavailable;
        }
        target(&host, &chart, &dimension, self.streaming.get())
            .map_or(Resolved::Gone, Resolved::Found)
    }

    fn may_train(&self) -> bool {
        self.queries.load(Relaxed) == 0 && self.streaming.get().is_none_or(|s| s.may_train())
    }
}

pub struct Ml {
    trainer: Arc<Trainer<Dimensions>>,
    /// New dimensions, whose models are not read yet.
    new: Mutex<Vec<Weak<Dimension>>>,
    /// It is made later.
    streaming: Arc<OnceLock<Arc<Streaming>>>,
    /// Of the state of all hosts, as of the last detection.
    bytes: AtomicU64,
}

/// Reads the configuration and opens `ml.db`. `None` when machine learning is off. `queries` counts the queries of users that
/// run now.
pub async fn open(
    parts: &mut Parts,
    settings: &Settings,
    queries: &Arc<AtomicUsize>,
) -> Option<Arc<Ml>> {
    let config = MlConfig::load(
        &settings.config,
        &Environment {
            update_every: u32::try_from(settings.db.update_every).unwrap_or(1),
            ml: settings.defaults.ml,
            is_parent: settings.facts.stream_parent,
            cpus: settings.threads.cpus,
            dbengine: settings.db.mode == DbMode::DbEngine,
        },
    );
    if !config.enabled {
        return None;
    }
    let location = nd_sqlite::Location::Directory(settings.directories.cache.clone());
    let databases = nd_sqlite::Config::new(location, settings::sqlite(&settings.config));
    let opened = tokio::task::spawn_blocking(move || nd_sqlite::open_ml(&databases)).await;
    let store = match opened {
        Ok(Ok(database)) => {
            let store = Arc::new(store::Models::new(database));
            let closed = store.clone();
            parts.on_stop_blocking(Step::Databases, "ml.db", move || {
                closed.close(CLOSE_PATIENCE);
            });
            Some(store as Arc<dyn ModelStore>)
        }
        Ok(Err(e)) => {
            tracing::error!("ML: models are not kept over a restart, as ml.db does not open: {e}");
            None
        }
        Err(_) => nd_log::fatal!("the start of machine learning panicked"),
    };
    let streaming = Arc::default();
    let registry = Dimensions {
        queries: queries.clone(),
        streaming: Arc::clone(&streaming),
    };
    Some(Arc::new(Ml {
        trainer: Arc::new(Trainer::new(Arc::new(config), registry, store)),
        new: Mutex::default(),
        streaming,
        bytes: AtomicU64::new(0),
    }))
}

impl Ml {
    pub fn connect(&self, streaming: &Arc<Streaming>) {
        // there is one
        let _ = self.streaming.set(streaming.clone());
    }

    /// The charts of the detection go to the parent too.
    pub fn streams_charts(&self) -> bool {
        self.trainer.config().stream_anomaly_charts
    }

    /// A trained model that a child sent.
    pub fn model_received(&self, host: &Arc<Host>, payload: &[u8]) {
        let find = |chart: &str, dimension: &str| {
            let Some(chart) = host.chart_by_id(chart) else {
                return Lookup::Unknown;
            };
            let Some(dimension) = chart.dimension(dimension) else {
                return Lookup::Unknown;
            };
            target(host, &chart, &dimension, self.streaming.get())
                .map_or(Lookup::NoMl, Lookup::Found)
        };
        // the trainer logs and counts what is wrong with it
        self.trainer
            .model_received(&host.machine_guid_text, payload, find);
    }
}

/// What the hooks of the model tell.
impl Ml {
    /// `hosts to skip from training` does not name it.
    pub fn takes(&self, hostname: &str) -> bool {
        self.trainer.config().host_enabled(hostname)
    }

    pub fn host_changed(&self, host: &Host) {
        if host_state(host).is_none() && self.takes(&host.info().hostname) {
            // when somebody was faster there is one already
            let _ = host
                .slots
                .get_or_init(SlotId::Ml, || Arc::new(MlHost::default()));
        }
    }

    pub fn chart_changed(&self, chart: &Chart) {
        let every = chart.update_every();
        let set = |of: &OfChart| of.update_every.store(every, Relaxed);
        if chart.slots.with(SlotId::Ml, set).is_some() {
            return;
        }
        let host = chart.host.upgrade();
        if host.is_some_and(|host| host_state(&host).is_some()) {
            let _ = chart.slots.get_or_init(SlotId::Ml, || {
                Arc::new(OfChart {
                    points: MlChart::default(),
                    update_every: AtomicU32::new(every),
                })
            });
        }
    }

    pub fn dimension_changed(&self, chart: &Chart, dimension: &Arc<Dimension>) {
        let is_known = |_: &OfDimension| ();
        if dimension.slots.with(SlotId::Ml, is_known).is_some() {
            return;
        }
        let Some(of_chart) = chart.slots.get::<OfChart>(SlotId::Ml) else {
            return;
        };
        let Some(host) = chart.host.upgrade().and_then(|host| host_state(&host)) else {
            return;
        };
        let is_on = self.trainer.config().chart_enabled(&chart.info().name);
        let _ = dimension.slots.get_or_init(SlotId::Ml, || {
            Arc::new(OfDimension {
                state: MlDimension::new(is_on),
                chart: of_chart,
                host,
            })
        });
        self.new.lock().push(Arc::downgrade(dimension));
    }

    /// Trains and judges the dimensions of a host from now on.
    pub fn start_host(&self, host: &Host) {
        let Some(state) = host_state(host) else {
            return;
        };
        state.start(|| {
            for chart in host.charts() {
                for dimension in chart.dimensions() {
                    self.enqueue(&dimension);
                }
            }
        });
    }

    /// Nobody collects the host any more. What is known of its dimensions is forgotten.
    pub fn stop_host(&self, host: &Host) {
        let Some(state) = host_state(host) else {
            return;
        };
        state.stop(|| {
            for chart in host.charts() {
                let _ = chart
                    .slots
                    .with(SlotId::Ml, |of: &OfChart| of.points.reset());
                for dimension in chart.dimensions() {
                    let reset = |of: &OfDimension| of.state.reset();
                    let _ = dimension.slots.with(SlotId::Ml, reset);
                }
            }
        });
    }

    fn enqueue(&self, dimension: &Arc<Dimension>) {
        let enqueue = |of: &OfDimension| {
            let key = Arc::downgrade(dimension);
            self.trainer.enqueue(key, &of.state);
        };
        let _ = dimension.slots.with(SlotId::Ml, enqueue);
    }

    pub fn point_begins(&self, chart: &Chart) {
        let begin = |of: &OfChart| of.points.begin();
        let _ = chart.slots.with(SlotId::Ml, begin);
    }

    /// The anomaly bit of a sample, or of a gap. `None` for a dimension without machine learning.
    pub fn is_anomalous(&self, dimension: &Dimension, value: Option<f64>) -> Option<bool> {
        let judge = |of: &OfDimension| {
            let every = of.chart.update_every.load(Relaxed);
            let config = self.trainer.config();
            let points = &of.chart.points;
            points.is_anomalous(config, &of.host, &of.state, every, value)
        };
        dimension.slots.with(SlotId::Ml, judge)
    }

    /// The child has judged the sample.
    pub fn received(&self, dimension: &Dimension, is_anomalous: bool) {
        let note = |of: &OfDimension| {
            let points = &of.chart.points;
            points.received(&of.host, &of.state, is_anomalous);
        };
        let _ = dimension.slots.with(SlotId::Ml, note);
    }

    pub fn point_ends(&self, chart: &Chart) {
        let end = |of: &OfChart| of.points.end(self.trainer.counters());
        let _ = chart.slots.with(SlotId::Ml, end);
    }
}

impl Ml {
    /// Gives new dimensions their models of the last run, and has them trained. Returns whether there are more.
    fn load_new(&self) -> bool {
        let (some, has_more) = {
            let mut new = self.new.lock();
            let left = new.len().saturating_sub(LOAD_AT_ONCE);
            (new.split_off(left), left > 0)
        };
        let mut is_there = true;
        for dimension in some.iter().filter_map(Weak::upgrade) {
            let Some(chart) = dimension.chart.upgrade() else {
                continue;
            };
            let Some(host) = chart.host.upgrade() else {
                continue;
            };
            // these models are not sent
            let Some(target) = target(&host, &chart, &dimension, None) else {
                continue;
            };
            // a database that is gone is not asked for each of them
            is_there = is_there && self.trainer.load_models(&target);
            if target.of.host.running() {
                self.enqueue(&dimension);
            }
        }
        has_more
    }

    /// The step of each second: the rates of all hosts, and their charts.
    fn detect(&self, hosts: &Hosts, localhost: &Host, charts: &mut MlCharts) {
        let config = self.trainer.config();
        let update_every = localhost.info().update_every;
        let now = now_s();
        let mut bytes = 0;
        for host in hosts.all() {
            let Some(state) = host_state(&host) else {
                continue;
            };
            // no hook says that a plugin made a host its virtual node
            if host.is_virtual() && !host.flags().contains(HostFlags::ARCHIVED) {
                self.start_host(&host);
            }
            if !state.running() {
                continue;
            }
            let of_charts: Vec<(Arc<ChartInfo>, Arc<OfChart>)> = host
                .charts()
                .iter()
                .filter(|chart| chart.is_available_for_exporting_and_alerts())
                .filter_map(|chart| Some((chart.info().clone(), chart.slots.get(SlotId::Ml)?)))
                .collect();
            let points = of_charts
                .iter()
                .map(|(info, of)| (&*info.context, &of.points));
            if let Some(found) = state.detect(config, now, update_every, points) {
                bytes += found.counts.bytes;
                let with_statistics = config.statistics_charts;
                charts.host(&host, localhost, &found, update_every, with_statistics);
            }
        }
        self.bytes.store(bytes, Relaxed);
    }

    /// For the charts of the daemon. `None` without `enable statistics charts`.
    pub fn figures(&self) -> Option<nd_pulse::Ml> {
        self.trainer
            .config()
            .statistics_charts
            .then(|| nd_pulse::Ml {
                counters: self.trainer.counters().clone(),
                bytes: self.bytes(),
            })
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Relaxed)
    }

    /// Whether this host has machine learning, also while nobody collects it.
    pub fn is_on(host: &Host) -> bool {
        host_state(host).is_some()
    }

    /// The members of `/api/v1/ml_info`: none for a host without machine learning.
    pub fn write_detection(host: &Host, json: &mut JsonWriter) {
        nd_ml::write_detection_info(host_state(host).as_deref(), json);
    }
}

/// Starts the threads. The local host is trained from now on.
pub fn start(parts: &mut Parts, ml: &Arc<Ml>, hosts: &Arc<Hosts>, localhost: &Arc<Host>) {
    ml.start_host(localhost);
    match Workers::start(ml.trainer.clone()) {
        Ok(workers) => {
            parts.on_stop_blocking(Step::MachineLearning, "training", move || workers.stop());
        }
        Err(e) => nd_log::fatal!("cannot start the threads of machine learning: {e}"),
    }
    let loading = ml.clone();
    parts.while_blocking(Step::MachineLearning, "models", LOAD_EVERY, move || {
        loading.load_new()
    });
    let (ml, hosts, localhost) = (ml.clone(), hosts.clone(), localhost.clone());
    let sink = HostSink::new(localhost.clone());
    let mut charts = MlCharts::default();
    parts.ticking(
        Step::MachineLearning,
        "detection",
        "ML[detect]",
        Duration::from_secs(1),
        move |_| {
            ml.detect(&hosts, &localhost, &mut charts);
            charts.forget_removed(&hosts);
            let trainer = &ml.trainer;
            if trainer.config().statistics_charts {
                let (queue, workers) = (trainer.queue(), trainer.worker_stats());
                charts.training(&sink, &queue, &workers, localhost.info().update_every);
            }
        },
    );
}

/// `None` for a host without machine learning.
pub fn metrics(host: &Host) -> Option<MlMetrics> {
    let counts = host_state(host)?.counts();
    Some(MlMetrics {
        anomalous: counts.anomalous,
        normal: counts.normal,
        trained: counts.trained,
        pending: counts.pending,
        silenced: counts.silenced,
    })
}

/// What the API asks.
pub struct Facts {
    pub ml: Option<Arc<Ml>>,
    pub streaming: Arc<Streaming>,
    /// When the daemon did.
    pub started: Seconds,
}

impl MlFacts for Facts {
    fn state(&self, host: &Arc<Host>) -> MlState {
        if !Ml::is_on(host) {
            return MlState {
                status: "disabled",
                kind: "disabled",
            };
        }
        let status = match host.status(now_s(), self.started).ingest {
            IngestStatus::Offline | IngestStatus::Archived => "offline",
            _ => "online",
        };
        MlState {
            status,
            kind: if self.streaming.has_models_of_child(host) {
                "received"
            } else {
                "self"
            },
        }
    }

    fn metrics(&self, host: &Arc<Host>) -> Option<MlMetrics> {
        metrics(host)
    }

    fn write_info(&self, host: &Arc<Host>, json: &mut JsonWriter) {
        match &self.ml {
            Some(ml) if Ml::is_on(host) => ml.trainer.config().write_info(json),
            _ => json.member_add_boolean("enabled", false),
        }
    }
}
