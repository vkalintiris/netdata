// SPDX-License-Identifier: GPL-3.0-or-later
//! The flush holds what receiving needs, so its cost must not grow with the square of the number of metrics.

use std::time::{Duration, Instant};

use nd_statsd::{Apps, Options, Statsd};

#[test]
fn many_new_metrics_of_a_pattern_dimension() {
    const NAMES: usize = 30_000;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("statsd.d")).unwrap();
    std::fs::write(
        dir.path().join("statsd.d/a.conf"),
        "[app]\nname = a\nmetrics = app.*\nprivate charts = no\n\
         [c]\ndimension = app.1 first\ndimension = pattern 'app.*' ''\n",
    )
    .unwrap();
    let apps = Apps::load(dir.path(), dir.path());
    let options = Options {
        internal_charts: false,
        ..Options::default()
    };
    let mut statsd = Statsd::new(options, apps);
    let lines: String = (0..NAMES).map(|i| format!("app.{i}:{i}|c\n")).collect();
    statsd.process(lines.as_bytes(), 1);

    let start = Instant::now();
    let flush = statsd.flush(1);
    // tens of milliseconds; searching every dimension for every name takes seconds
    let took = start.elapsed();
    assert!(took < Duration::from_secs(2), "{took:?}");

    let chart = &flush.charts.first().unwrap();
    // `app.1` feeds two dimensions, which get the value type and a number as a suffix
    assert_eq!(chart.values.len(), NAMES + 1);
    assert!(chart.values.iter().all(Option::is_some));
    let ids: std::collections::HashSet<&str> = chart
        .chart
        .dimensions
        .iter()
        .map(|d| d.id.as_str())
        .collect();
    assert_eq!(ids.len(), NAMES + 1);
    assert!(ids.contains("app.1_last1") && ids.contains("app.1_last2"));
}
