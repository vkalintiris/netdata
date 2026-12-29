// SPDX-License-Identifier: GPL-3.0-or-later
//! The `[ml]` section of netdata.conf: the names, defaults and limits of C.
//!
//! C: `ml_config_load()` and `ml_config_migrate()` in `ml/ml_config.cc`. The options are read in the order C reads them,
//! because the generated netdata.conf shows that order.

use nd_config::{Config, OnDemand};
use nd_ml_core::{FeatureShape, features::smoothing_window};
use nd_text::{
    JsonWriter, SimplePattern,
    pattern::{PrefixMode, Separators},
};
use nd_timegroup::TimeGrouping;

const SECTION: &str = "ml";
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const SCORE_THRESHOLD: f64 = 0.99;

/// What the options depend on.
#[derive(Clone, Copy, Debug)]
pub struct Environment {
    /// `update every` of the daemon's profile.
    pub update_every: u32,
    /// The default of `enabled`, from the profile.
    pub ml: OnDemand,
    /// Whether this daemon accepts children.
    pub is_parent: bool,
    pub cpus: usize,
    /// Whether the default database mode is dbengine.
    pub dbengine: bool,
}

/// The options after their limits were applied. Times are in seconds.
#[derive(Clone, Debug)]
pub struct MlConfig {
    pub enabled: bool,
    pub training_window: u32,
    pub min_training_window: u32,
    pub max_training_vectors: usize,
    pub max_samples_to_smooth: usize,
    pub train_every: u32,
    pub models_per_dimension: u32,
    pub delete_models_older_than: u32,
    pub diff_n: usize,
    pub lag_n: usize,
    pub max_kmeans_iterations: u32,
    pub dimension_score_threshold: f64,
    pub host_anomaly_rate_threshold: f64,
    pub grouping: TimeGrouping,
    pub grouping_duration: u32,
    pub training_threads: usize,
    pub flush_batch_size: usize,
    pub suppression_window: u32,
    pub suppression_threshold: u32,
    pub statistics_charts: bool,
    pub stream_anomaly_charts: bool,
    pub hosts_to_skip: String,
    pub charts_to_skip: String,
    profile_update_every: u32,
    hosts_pattern: SimplePattern,
    charts_pattern: SimplePattern,
}

fn pattern(text: &str) -> SimplePattern {
    SimplePattern::new(text, Separators::Whitespace, PrefixMode::Exact, true)
}

/// Old files count the training data in samples. Their options become the ones counted in time, in memory only.
fn migrate(config: &Config, update_every: u32) {
    const OLD: [&str; 6] = [
        "maximum num samples to train",
        "minimum num samples to train",
        "num samples to diff",
        "num samples to smooth",
        "num samples to lag",
        "random sampling ratio",
    ];
    let has_old = OLD.iter().any(|name| config.exists(SECTION, name));
    let has_new =
        config.exists(SECTION, "training window") || config.exists(SECTION, "max training vectors");
    if !has_old || has_new {
        return;
    }

    let number = |name, default| config.get_number(SECTION, name, default).max(0);
    let max_samples = number("maximum num samples to train", 21600);
    let min_samples = number("minimum num samples to train", 900);
    let train_every = config.get_duration_seconds(SECTION, "train every", 3 * HOUR);
    let diff = number("num samples to diff", 1);
    let smooth = number("num samples to smooth", 3);
    let lag = number("num samples to lag", 5);
    let ratio = config.get_double(SECTION, "random sampling ratio", 0.2);

    let update_every = i64::from(update_every);
    let window = max_samples.saturating_mul(update_every);
    let min_window = min_samples.saturating_mul(update_every);
    let effective = if diff > 0 {
        max_samples - 1
    } else {
        max_samples
    };
    let vectors = (effective as f64 * ratio) as i64;

    config.set(SECTION, "training window", &format!("{}h", window / HOUR));
    config.set(
        SECTION,
        "min training window",
        &format!("{}m", min_window / 60),
    );
    config.set_number(SECTION, "max training vectors", vectors);
    config.set_number(SECTION, "max samples to smooth", smooth);
    config.set_duration_seconds(SECTION, "train every", train_every);
    config.set_number(SECTION, "num samples to diff", diff);
    config.set_number(SECTION, "num samples to lag", lag);
    for name in [OLD[0], OLD[1], OLD[3], OLD[5]] {
        config.move_option((SECTION, name), (SECTION, &format!("obsolete {name}")));
    }
    tracing::info!(
        "ML configuration migrated from sample-based to time-based: training window {window} seconds, \
         {vectors} training vectors"
    );
}

impl MlConfig {
    /// Reads the section, writing back what C writes back.
    ///
    /// A number below the range of its option is taken as the lowest, negative ones too. C reads most of them as
    /// unsigned, so there a negative one becomes the highest.
    pub fn load(config: &Config, env: &Environment) -> Self {
        migrate(config, env.update_every);

        let enabled = config.get_on_demand(SECTION, "enabled", env.ml);
        let duration = |name, default: i64, min: i64, max: i64| {
            config
                .get_duration_seconds(SECTION, name, default)
                .clamp(min, max) as u32
        };
        let number = |name, default: i64, min: i64, max: i64| {
            config.get_number(SECTION, name, default).clamp(min, max)
        };

        let mut training_window = duration("training window", 6 * HOUR, HOUR, DAY);
        let mut min_training_window = duration("min training window", 900, 900, 6 * HOUR);
        let max_training_vectors = number("max training vectors", 1440, 2, DAY) as usize;
        let max_samples_to_smooth = number("max samples to smooth", 3, 0, 5) as usize;
        let train_every = duration("train every", 3 * HOUR, HOUR, 6 * HOUR);
        let models_per_dimension = number("number of models per dimension", 18, 1, 168) as u32;
        let delete_models_older_than = duration("delete models older than", 7 * DAY, DAY, 7 * DAY);
        let diff_n = number("num samples to diff", 1, 0, 1) as usize;
        let lag_n = number("num samples to lag", 5, 1, 5) as usize;
        let max_kmeans_iterations =
            number("maximum number of k-means iterations", 1000, 500, 1000) as u32;

        let configured = config.get_double(
            SECTION,
            "dimension anomaly score threshold",
            SCORE_THRESHOLD,
        );
        let dimension_score_threshold = if configured.is_nan() {
            SCORE_THRESHOLD
        } else {
            configured.clamp(0.01, 1.0)
        };
        if dimension_score_threshold != configured {
            tracing::warn!(
                "ML: dimension anomaly score threshold {configured} is outside the range 0.01 - 1.00, using \
                 {dimension_score_threshold}"
            );
        }

        let host_rate = config.get_double(SECTION, "host anomaly rate threshold", 1.0);
        // not `clamp`: that keeps NaN, and C turns it into the lower limit
        #[allow(clippy::manual_clamp)]
        let host_anomaly_rate_threshold = host_rate.max(0.1).min(10.0);
        let method = config.get(SECTION, "anomaly detection grouping method", "average");
        let grouping_duration = duration("anomaly detection grouping duration", 300, 60, 900);

        let default_threads = if env.is_parent {
            (env.cpus / 4).clamp(1, 256)
        } else {
            1
        };
        let threads = config.get_number(SECTION, "num training threads", default_threads as i64);
        // never below 4, also on smaller machines
        let training_threads = threads.min(env.cpus as i64).max(4) as usize;
        let flush_batch_size = number("flush models batch size", 256, 8, 512) as usize;

        let window =
            config.get_duration_seconds(SECTION, "dimension anomaly rate suppression window", 900);
        let threshold = config.get_number(
            SECTION,
            "dimension anomaly rate suppression threshold",
            window / 2,
        );
        let statistics_charts = config.get_bool(SECTION, "enable statistics charts", true);

        if min_training_window >= training_window {
            tracing::error!(
                "invalid min/max training window found ({min_training_window} >= {training_window})"
            );
            min_training_window = HOUR as u32;
            training_window = 6 * HOUR as u32;
        }
        let suppression_window = window.clamp(1, i64::from(training_window)) as u32;
        let suppression_threshold = threshold.clamp(1, i64::from(suppression_window)) as u32;

        let grouping = match TimeGrouping::from_name(&method) {
            Some(grouping) if grouping.is_condition() => {
                tracing::error!(
                    "ML: anomaly detection grouping method '{method}' requires a condition, which cannot be given \
                     here - using 'average'"
                );
                TimeGrouping::Average
            }
            Some(grouping) => grouping,
            None => TimeGrouping::Average,
        };

        let hosts_to_skip = config.get(SECTION, "hosts to skip from training", "!*");
        // the daemon's own anomaly charts are never trained
        let charts_to_skip = format!(
            "anomaly_detection.* {}",
            config.get(SECTION, "charts to skip from training", "netdata.*")
        );
        let stream_anomaly_charts =
            config.get_bool(SECTION, "stream anomaly detection charts", true);

        let enabled = match enabled {
            OnDemand::No => false,
            OnDemand::Yes => true,
            OnDemand::Auto if env.dbengine => true,
            OnDemand::Auto => {
                config.set_bool(SECTION, "enabled", false);
                false
            }
        };

        Self {
            enabled,
            training_window,
            min_training_window,
            max_training_vectors,
            max_samples_to_smooth,
            train_every,
            models_per_dimension,
            delete_models_older_than,
            diff_n,
            lag_n,
            max_kmeans_iterations,
            dimension_score_threshold,
            host_anomaly_rate_threshold,
            grouping,
            grouping_duration,
            training_threads,
            flush_batch_size,
            suppression_window,
            suppression_threshold,
            statistics_charts,
            stream_anomaly_charts,
            hosts_pattern: pattern(&hosts_to_skip),
            charts_pattern: pattern(&charts_to_skip),
            hosts_to_skip,
            charts_to_skip,
            profile_update_every: env.update_every,
        }
    }

    /// Whether a host gets ML state. Hosts without it have no state for their charts and dimensions either.
    pub fn host_enabled(&self, hostname: &str) -> bool {
        self.enabled && !self.hosts_pattern.matches(hostname)
    }

    /// Whether the dimensions of a chart are trained and judged, by the chart's name when the dimension is created.
    pub fn chart_enabled(&self, chart_name: &str) -> bool {
        !self.charts_pattern.matches(chart_name)
    }

    /// How raw values of a chart become feature vectors. Slow charts are not smoothed.
    pub(crate) fn shape(&self, update_every: u32) -> Option<FeatureShape> {
        let smooth = smoothing_window(
            update_every,
            self.profile_update_every,
            self.max_samples_to_smooth,
        );
        // the limits of the options are those of the shape, so there is always one
        FeatureShape::new(self.diff_n, smooth, self.lag_n)
    }

    /// The members of `ml-info` in `/api/v1/info`, for a host with ML state. A host without it has only
    /// `"enabled":false`. C: `ml_host_get_info()`.
    pub fn write_info(&self, json: &mut JsonWriter) {
        json.member_add_uint64("version", 1);
        json.member_add_boolean("enabled", self.enabled);
        for (key, value) in [
            ("training-window", u64::from(self.training_window)),
            ("min-training-window", u64::from(self.min_training_window)),
            ("max-training-vectors", self.max_training_vectors as u64),
            ("max-samples-to-smooth", self.max_samples_to_smooth as u64),
            ("train-every", u64::from(self.train_every)),
            ("diff-n", self.diff_n as u64),
            ("lag-n", self.lag_n as u64),
            ("max-kmeans-iters", u64::from(self.max_kmeans_iterations)),
        ] {
            json.member_add_uint64(key, value);
        }
        json.member_add_double(
            "dimension-anomaly-score-threshold",
            self.dimension_score_threshold,
        );
        json.member_add_string("anomaly-detection-grouping-method", self.grouping.name());
        json.member_add_int64(
            "anomaly-detection-query-duration",
            i64::from(self.grouping_duration),
        );
        json.member_add_string("hosts-to-skip", &self.hosts_to_skip);
        json.member_add_string("charts-to-skip", &self.charts_to_skip);
    }
}
