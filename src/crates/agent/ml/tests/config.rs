//! The options of `[ml]`, against `ml_config_load()` of C.

mod common;

use common::{config, environment};
use nd_config::{Config, OnDemand};
use nd_ml::{Environment, MlConfig};
use nd_timegroup::TimeGrouping;

#[test]
fn defaults() {
    let c = config(&[]);
    assert!(c.enabled && c.statistics_charts && c.stream_anomaly_charts);
    assert_eq!(
        (c.training_window, c.min_training_window, c.train_every),
        (21600, 900, 10800)
    );
    assert_eq!(
        (
            c.max_training_vectors,
            c.max_samples_to_smooth,
            c.diff_n,
            c.lag_n
        ),
        (1440, 3, 1, 5)
    );
    assert_eq!(
        (c.models_per_dimension, c.delete_models_older_than),
        (18, 604_800)
    );
    assert_eq!(
        (
            c.max_kmeans_iterations,
            c.training_threads,
            c.flush_batch_size
        ),
        (1000, 4, 256)
    );
    assert_eq!(c.dimension_score_threshold, 0.99);
    assert_eq!(c.host_anomaly_rate_threshold, 1.0);
    assert_eq!(c.grouping, TimeGrouping::Average);
    assert_eq!(c.grouping_duration, 300);
    assert_eq!((c.suppression_window, c.suppression_threshold), (900, 450));
    assert_eq!(c.hosts_to_skip, "!*");
    assert_eq!(c.charts_to_skip, "anomaly_detection.* netdata.*");
    assert!(c.host_enabled("anything"));
    assert!(!c.chart_enabled("netdata.uptime") && !c.chart_enabled("anomaly_detection.x"));
    assert!(c.chart_enabled("system.cpu"));
}

#[test]
fn limits() {
    let c = config(&[
        ("training window", "2d"),
        ("min training window", "1s"),
        ("max training vectors", "1"),
        ("max samples to smooth", "9"),
        ("train every", "1m"),
        ("number of models per dimension", "1000"),
        ("delete models older than", "1h"),
        ("num samples to diff", "4"),
        ("num samples to lag", "0"),
        ("maximum number of k-means iterations", "1"),
        ("dimension anomaly score threshold", "nan"),
        ("host anomaly rate threshold", "100"),
        ("anomaly detection grouping method", "countif"),
        ("anomaly detection grouping duration", "1h"),
        ("num training threads", "100"),
        ("flush models batch size", "1"),
        ("dimension anomaly rate suppression window", "2d"),
        ("hosts to skip from training", "db*"),
        ("charts to skip from training", "disk.*"),
    ]);
    assert_eq!(
        (c.training_window, c.min_training_window, c.train_every),
        (86400, 900, 3600)
    );
    assert_eq!(
        (
            c.max_training_vectors,
            c.max_samples_to_smooth,
            c.diff_n,
            c.lag_n
        ),
        (2, 5, 1, 1)
    );
    assert_eq!(
        (c.models_per_dimension, c.delete_models_older_than),
        (168, 86400)
    );
    assert_eq!(
        (
            c.max_kmeans_iterations,
            c.training_threads,
            c.flush_batch_size
        ),
        (500, 8, 8)
    );
    assert_eq!(c.dimension_score_threshold, 0.99);
    assert_eq!(c.host_anomaly_rate_threshold, 10.0);
    assert_eq!(c.grouping, TimeGrouping::Average);
    assert_eq!(c.grouping_duration, 900);
    assert_eq!(
        (c.suppression_window, c.suppression_threshold),
        (86400, 86400)
    );
    assert!(!c.host_enabled("db1") && c.host_enabled("web1"));
    assert!(!c.chart_enabled("disk.io") && c.chart_enabled("netdata.uptime"));

    // the minimum must be below the window
    let c = config(&[("training window", "1h"), ("min training window", "6h")]);
    assert_eq!((c.min_training_window, c.training_window), (3600, 21600));
}

#[test]
fn enabled_depends_on_the_profile_and_the_database() {
    let file = Config::new();
    let env = Environment {
        dbengine: false,
        ..environment()
    };
    assert!(!MlConfig::load(&file, &env).enabled);
    assert_eq!(file.get("ml", "enabled", ""), "no");

    let iot = Environment {
        ml: OnDemand::No,
        ..environment()
    };
    assert!(!MlConfig::load(&Config::new(), &iot).enabled);
}

#[test]
fn options_counted_in_samples_are_migrated() {
    let file = Config::new();
    for (name, value) in [
        ("maximum num samples to train", "14400"),
        ("minimum num samples to train", "3600"),
        ("random sampling ratio", "0.1"),
    ] {
        file.set("ml", name, value);
    }
    let c = MlConfig::load(&file, &environment());
    assert_eq!(
        (
            c.training_window,
            c.min_training_window,
            c.max_training_vectors
        ),
        (14400, 3600, 1439)
    );
    assert!(!file.exists("ml", "random sampling ratio"));
    assert!(file.exists("ml", "obsolete random sampling ratio"));
}

#[test]
fn negative_numbers_are_the_lowest_of_their_range() {
    let c = config(&[
        ("max training vectors", "-1"),
        ("number of models per dimension", "-1"),
        ("num training threads", "-4"),
        ("flush models batch size", "-1"),
    ]);
    assert_eq!(
        (
            c.max_training_vectors,
            c.models_per_dimension,
            c.training_threads,
            c.flush_batch_size
        ),
        (2, 1, 4, 8)
    );
}
