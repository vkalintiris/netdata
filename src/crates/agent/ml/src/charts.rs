// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of ML: what C creates in `ml/ad_charts.cc`, and the values of each update.
//!
//! All are of plugin `ml.plugin` and take `update every` from localhost, except those of [`Scope::Pulse`]. The values
//! of a chart are in the order of its dimensions.

use nd_base::{Algorithm, ChartType};

use crate::{Counters, Detection, QueueSnapshot, WorkerStats};

pub const PLUGIN: &str = "ml.plugin";

/// Where a chart is created, and how its id is formed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// On each host with ML: id `<id>_on_<machine guid of localhost>`, name `<id>_on_<hostname of localhost>`.
    Host,
    /// On localhost.
    Localhost,
    /// On localhost, by the self-monitoring thread with its `update every`, when its extended statistics are on.
    Pulse,
}

#[derive(Clone, Copy, Debug)]
pub struct ChartSpec {
    pub scope: Scope,
    /// Only with `enable statistics charts`.
    pub statistics: bool,
    /// Whether the chart is flagged as one of anomaly detection, which `stream anomaly detection charts` decides
    /// about.
    pub anomaly_detection: bool,
    pub type_id: &'static str,
    /// For a worker's chart, `#` stands for its number.
    pub id: &'static str,
    pub context: &'static str,
    pub family: &'static str,
    pub title: &'static str,
    pub units: &'static str,
    pub module: &'static str,
    pub priority: i32,
    pub chart_type: ChartType,
    /// Empty for the chart of contexts, which has one dimension per context.
    pub dimensions: &'static [&'static str],
    pub algorithm: Algorithm,
    pub multiplier: i32,
    pub divisor: i32,
}

const FAMILY: &str = "machine learning";

const fn chart(
    scope: Scope,
    id: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    dimensions: &'static [&'static str],
) -> ChartSpec {
    ChartSpec {
        scope,
        statistics: true,
        anomaly_detection: true,
        type_id: "netdata",
        id,
        context,
        family: FAMILY,
        title,
        units,
        module: "training",
        priority,
        chart_type: ChartType::Line,
        dimensions,
        algorithm: Algorithm::Absolute,
        multiplier: 1,
        divisor: 1,
    }
}

/// A chart of anomaly detection itself: always there, type `anomaly_detection`.
const fn detection(
    id: &'static str,
    family: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    dimensions: &'static [&'static str],
) -> ChartSpec {
    ChartSpec {
        statistics: false,
        type_id: "anomaly_detection",
        family,
        module: "detection",
        ..chart(Scope::Host, id, context, title, units, priority, dimensions)
    }
}

pub const ML_STATUS: ChartSpec = chart(
    Scope::Host,
    "machine_learning_status",
    "netdata.ml_status",
    "Machine learning status",
    "dimensions",
    890002,
    &["enabled", "disabled-sp"],
);

pub const METRIC_TYPES: ChartSpec = chart(
    Scope::Host,
    "metric_types",
    "netdata.ml_metric_types",
    "Dimensions by metric type",
    "dimensions",
    890003,
    &["constant", "variable"],
);

pub const TRAINING_STATUS: ChartSpec = chart(
    Scope::Host,
    "training_status",
    "netdata.ml_training_status",
    "Training status of dimensions",
    "dimensions",
    890004,
    &[
        "untrained",
        "pending-without-model",
        "trained",
        "pending-with-model",
        "silenced",
        "with-model",
    ],
);

pub const DIMENSIONS: ChartSpec = ChartSpec {
    module: "training",
    ..detection(
        "dimensions",
        "dimensions",
        "anomaly_detection.dimensions",
        "Anomaly detection dimensions",
        "dimensions",
        39181,
        &["anomalous", "normal"],
    )
};

pub const ML_RUNNING: ChartSpec = detection(
    "ml_running",
    "anomaly_detection",
    "anomaly_detection.ml_running",
    "ML running",
    "boolean",
    890001,
    &["ml_running"],
);

pub const ANOMALY_RATE: ChartSpec = ChartSpec {
    divisor: 100,
    ..detection(
        "anomaly_rate",
        "anomaly_rate",
        "anomaly_detection.anomaly_rate",
        "Percentage of anomalous dimensions",
        "percentage",
        39182,
        &["anomaly_rate"],
    )
};

pub const CONTEXT_ANOMALY_RATE: ChartSpec = ChartSpec {
    divisor: 100,
    chart_type: ChartType::Stacked,
    ..detection(
        "context_anomaly_rate",
        "anomaly_rate",
        "anomaly_detection.context_anomaly_rate",
        "Percentage of anomalous dimensions by context",
        "percentage",
        39183,
        &[],
    )
};

pub const DETECTOR_EVENTS: ChartSpec = detection(
    "anomaly_detection",
    "anomaly_detection",
    "anomaly_detection.detector_events",
    "Anomaly detection events",
    "status",
    39184,
    &["above_threshold", "new_anomaly_event"],
);

pub const QUEUE_OPS: ChartSpec = ChartSpec {
    algorithm: Algorithm::Incremental,
    ..chart(
        Scope::Localhost,
        "training_queue_ops",
        "netdata.ml_queue_ops",
        "Training queue operations",
        "count",
        890007,
        &[
            "pushed create model",
            "popped create model",
            "pushed add model",
            "popped add models",
        ],
    )
};

pub const QUEUE_SIZE: ChartSpec = chart(
    Scope::Localhost,
    "training_queue_size",
    "netdata.ml_queue_size",
    "Training queue size",
    "count",
    890007,
    &["items"],
);

pub const TRAINING_PASS: ChartSpec = chart(
    Scope::Localhost,
    "training_queue_pass",
    "netdata.ml_training_pass",
    "Training pass",
    "dimensions",
    890010,
    &["entries", "key-0 entries"],
);

pub const WORKER_TIME: ChartSpec = ChartSpec {
    algorithm: Algorithm::Incremental,
    divisor: 1000,
    ..chart(
        Scope::Localhost,
        "training_queue_#_time_stats",
        "netdata.ml_training_time_stats",
        "Training time stats",
        "microseconds",
        890008,
        &[
            "allotted",
            "consumed",
            "remaining",
            "pass resolve",
            "pass sort",
        ],
    )
};

pub const WORKER_RESULTS: ChartSpec = ChartSpec {
    algorithm: Algorithm::Incremental,
    ..chart(
        Scope::Localhost,
        "training_queue_#_results",
        "netdata.ml_training_results",
        "Training results",
        "events",
        890009,
        &[
            "ok",
            "invalid-queries",
            "not-enough-values",
            "null-acquired-dimensions",
            "chart-under-replication",
        ],
    )
};

/// A chart of the self-monitoring thread. C gives it no context, so it is `type.id`.
const fn pulse(
    id: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    dimensions: &'static [&'static str],
) -> ChartSpec {
    ChartSpec {
        anomaly_detection: false,
        module: "detection",
        ..chart(Scope::Pulse, id, context, title, units, 890002, dimensions)
    }
}

pub const MODELS_CONSULTED: ChartSpec = ChartSpec {
    algorithm: Algorithm::Incremental,
    chart_type: ChartType::Area,
    ..pulse(
        "ml_models_consulted",
        "netdata.ml_models_consulted",
        "KMeans models used for prediction",
        "models",
        &["num_models_consulted"],
    )
};

pub const MODELS_STREAMED: ChartSpec = ChartSpec {
    algorithm: Algorithm::Incremental,
    ..pulse(
        "ml_models_streamed",
        "netdata.ml_models_streamed",
        "KMeans models streamed",
        "models",
        &["received", "sent", "ignored", "deserialization failures"],
    )
};

/// The value is in KiB: the bytes of the state of all dimensions, summed over [`Detection::counts`].
pub const MEMORY_USED: ChartSpec = ChartSpec {
    multiplier: 1024,
    ..pulse(
        "ml_memory_used",
        "netdata.ml_memory_used",
        "ML memory usage",
        "bytes",
        &["used"],
    )
};

impl ChartSpec {
    /// The id of the chart of a worker.
    pub fn worker_id(&self, worker: usize) -> String {
        self.id.replace('#', &worker.to_string())
    }
}

/// The values of the charts of a host, without the chart of contexts, whose values are [`Detection::contexts`].
/// The detector events are missing while there is no rate to judge.
pub fn host_values(d: &Detection) -> Vec<(&'static ChartSpec, Vec<i64>)> {
    let c = &d.counts;
    let mut values: Vec<(&'static ChartSpec, Vec<i64>)> = vec![
        (&ML_STATUS, vec![c.enabled.into(), c.disabled.into()]),
        (&METRIC_TYPES, vec![c.constant.into(), c.variable.into()]),
        (
            &TRAINING_STATUS,
            vec![
                c.untrained.into(),
                0,
                c.trained.into(),
                0,
                c.silenced.into(),
                c.with_model.into(),
            ],
        ),
        (&DIMENSIONS, vec![c.anomalous.into(), c.normal.into()]),
        (&ML_RUNNING, vec![d.running.into()]),
        (&ANOMALY_RATE, vec![d.anomaly_rate]),
    ];
    if let Some((above, new)) = d.events {
        values.push((&DETECTOR_EVENTS, vec![above.into(), new.into()]));
    }
    values
}

fn int(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// The values of the queue charts of localhost. The chart of the pass is missing before the first pass.
pub fn queue_values(q: &QueueSnapshot) -> Vec<(&'static ChartSpec, Vec<i64>)> {
    let mut values: Vec<(&'static ChartSpec, Vec<i64>)> = vec![
        (
            &QUEUE_OPS,
            // models of children are installed as they arrive, so they never wait in the queue
            [q.pushed, q.popped, q.received_models, q.received_models]
                .map(int)
                .to_vec(),
        ),
        (&QUEUE_SIZE, vec![int(q.size)]),
    ];
    if q.passes > 0 {
        values.push((
            &TRAINING_PASS,
            vec![int(q.pass_entries), int(q.pass_entries_without_key)],
        ));
    }
    values
}

/// The values of the two charts of one worker.
pub fn worker_values(w: &WorkerStats) -> [(&'static ChartSpec, Vec<i64>); 2] {
    [
        (
            &WORKER_TIME,
            [
                w.allotted,
                w.consumed,
                w.remaining,
                w.pass_resolve,
                w.pass_sort,
            ]
            .map(|d| int(u64::try_from(d.as_micros()).unwrap_or(u64::MAX)))
            .to_vec(),
        ),
        (
            &WORKER_RESULTS,
            [
                w.ok,
                w.invalid_query,
                w.not_enough_values,
                w.unavailable,
                w.under_replication,
            ]
            .map(int)
            .to_vec(),
        ),
    ]
}

/// The values of the self-monitoring charts. `memory` is the sum of the bytes of all hosts.
pub fn pulse_values(counters: &Counters, memory: u64) -> [(&'static ChartSpec, Vec<i64>); 3] {
    let s = counters.snapshot();
    [
        (&MODELS_CONSULTED, vec![int(s.models_consulted)]),
        (
            &MODELS_STREAMED,
            [s.received, s.sent, s.ignored, s.failures]
                .map(int)
                .to_vec(),
        ),
        (&MEMORY_USED, vec![int(memory / 1024)]),
    ]
}
