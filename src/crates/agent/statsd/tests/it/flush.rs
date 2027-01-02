// SPDX-License-Identifier: GPL-3.0-or-later
//! Traffic in, charts out, beyond what the C recordings reach: silence, limits, tags and bad input.

use std::sync::Arc;

use nd_statsd::{Apps, Flush, Gaps, Options, Statsd};

use crate::{chart, values};

fn statsd(options: Options) -> Statsd {
    let options = Options {
        internal_charts: false,
        ..options
    };
    Statsd::new(options, Apps::default())
}

#[test]
fn silent_metrics_repeat_their_last_value_or_leave_gaps() {
    let mut s = statsd(Options::default());
    s.process(b"a:2|g\nb:2|c\nc:x|s\nd:4|ms\ne:k|d", 1);
    s.flush(1);
    let quiet = s.flush(2);
    assert_eq!(values(&quiet, "statsd_a.gauge"), [Some(2000)]);
    assert_eq!(values(&quiet, "statsd_b.counter"), [Some(2)]);
    assert_eq!(values(&quiet, "statsd_c.set"), [Some(0)]);
    assert_eq!(values(&quiet, "statsd_d.timer"), [Some(0); 6]);
    assert_eq!(values(&quiet, "statsd_e.dictionary"), [Some(1)]);

    let gaps = Gaps {
        gauges: true,
        counters: true,
        meters: true,
        timers: true,
        histograms: true,
        sets: true,
        dictionaries: true,
    };
    let mut s = statsd(Options {
        gaps,
        ..Options::default()
    });
    s.process(b"a:2|g\nb:2|c\nc:x|s\nd:4|ms\ne:k|d", 1);
    assert_eq!(s.flush(1).charts.len(), 5);
    assert!(s.flush(2).charts.is_empty());
}

#[test]
fn a_silent_chart_goes_obsolete_and_starts_again_when_it_is_back() {
    let mut s = statsd(Options {
        obsolete_after: 2,
        max_private_charts: 1,
        ..Options::default()
    });
    s.process(b"a:1|c", 10);
    assert_eq!(s.flush(10).charts.len(), 1);
    assert!(s.flush(12).obsolete.is_empty());
    let gone = s.flush(13);
    assert_eq!(gone.obsolete, ["statsd_a.counter"]);
    assert_eq!(values(&gone, "statsd_a.counter"), [Some(1)]);
    assert!(s.flush(14).charts.is_empty());
    // its place under the limit is free again, and it starts from nothing
    s.process(b"a:5|c", 15);
    assert_eq!(values(&s.flush(15), "statsd_a.counter"), [Some(5)]);
}

#[test]
fn private_chart_limit_holds_within_a_flush() {
    let mut s = statsd(Options {
        max_private_charts: 3,
        ..Options::default()
    });
    s.process(b"a:1|c\nb:1|c\nc:1|c\nd:1|c\ne:1|c", 1);
    assert_eq!(s.flush(1).charts.len(), 3);
    s.process(b"f:1|c", 2);
    assert_eq!(s.flush(2).charts.len(), 3);
}

#[test]
fn tags_redefine_the_chart() {
    let mut s = statsd(Options::default());
    s.process(b"a.b:1|g", 1);
    let first = chart(&s.flush(1), "statsd_a.b_gauge").unwrap().clone();
    s.process(b"a.b:1|g", 2);
    let same = s.flush(2);
    let same = chart(&same, "statsd_a.b_gauge").unwrap();
    assert!(Arc::ptr_eq(&first.chart, &same.chart));
    s.process(b"a.b:1|g|#units:\"kB\",family:mem,name:used", 3);
    let tagged = s.flush(3);
    let tagged = &chart(&tagged, "statsd_a.b_gauge").unwrap().chart;
    assert_eq!(
        (tagged.units.as_str(), tagged.family.as_str()),
        ("'kB'", "mem")
    );
    assert_eq!(tagged.dimensions[0].id, "gauge");
    assert_eq!(tagged.dimensions[0].name, "used");
}

#[test]
fn hostile_input() {
    let mut s = statsd(Options::default());
    for data in [
        &b""[..],
        b"\n\n::::|||@@@###",
        b"a:nan|ms\nb:inf|g\nc:-inf|h\nd:1e999|c|@0",
        b"e:999999999999999999999999|c\ne:999999999999999999999999|c|@0.001",
        b"\xff\xfe:\xff|d\n\xc3:1|c|#units:\xff,name:\x01",
        b"f:1|g|@nan\ng:1|ms|@-5",
    ] {
        s.process(data, 1);
    }
    let mut long = vec![b'a'; 70_000];
    long.extend_from_slice(b":1|c|#family:x");
    s.process(&long, 1);
    s.flush(1);
    s.flush(2);
}

/// The first flush of `names` metrics that one dimension takes by a pattern, and the processor time of it in microseconds.
fn flush_of_a_pattern_dimension(names: usize) -> (Flush, u64) {
    let dir = tempfile::tempdir().unwrap();
    let conf = "[app]\nname = a\nmetrics = app.*\nprivate charts = no\n\
                [c]\ndimension = app.1 first\ndimension = pattern 'app.*' ''\n";
    nd_test::write_files(dir.path(), &[("statsd.d/a.conf", conf)]);
    let apps = Apps::load(dir.path(), dir.path());
    let options = Options {
        internal_charts: false,
        ..Options::default()
    };
    let mut statsd = Statsd::new(options, apps);
    let lines: String = (0..names).map(|i| format!("app.{i}:{i}|c\n")).collect();
    statsd.process(lines.as_bytes(), 1);

    let used = || {
        let (user, system) = nd_sys::thread_processor_time().unwrap();
        user + system
    };
    let start = used();
    let flush = statsd.flush(1);
    (flush, used() - start)
}

#[test]
fn a_pattern_dimension_takes_many_new_metrics() {
    const NAMES: usize = 4000;
    let (flush, _) = flush_of_a_pattern_dimension(NAMES);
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

/// The flush holds what receiving needs. In processor time, which a busy machine does not stretch; Windows counts it in
/// steps that are too long.
#[cfg(unix)]
#[test]
fn the_time_of_a_flush_grows_with_the_metrics_not_with_their_square() {
    let (_, small) = flush_of_a_pattern_dimension(4000);
    let (_, large) = flush_of_a_pattern_dimension(32_000);
    // 8 times as many: about 8 times as long, and 64 times when it grows with the square
    assert!(large < 24 * small, "{small} us -> {large} us");
}
