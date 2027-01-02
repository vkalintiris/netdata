// SPDX-License-Identifier: GPL-3.0-or-later
//! What a chart of a collector becomes in the data model.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use nd_base::{Algorithm, ChartType, DbMode};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{ChartFlags, DimensionFlags, HostSpec, HostTier, Hosts, Settings};
use nd_storage::Priority;
use nd_system_info::SystemInfo;

use super::*;

/// A whole second: the point that ends at a second is then exactly the sample of that second.
const T0: Seconds = 1_700_000_000;

fn localhost() -> (Arc<Hosts>, Arc<Host>) {
    let hosts = Hosts::new(Settings::default(), Arc::new(()));
    let engine = Arc::new(MemTier::new(MemoryMode::Alloc, 3600, 1));
    let spec = HostSpec {
        machine_guid: "11111111-1111-1111-1111-111111111111",
        hostname: "here",
        registry_hostname: "",
        os: "linux",
        timezone: "UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: Arc::new(SystemInfo::default()),
        mode: DbMode::Alloc,
        history: 3600,
        tiers: Box::new([HostTier {
            engine,
            grouping: 1,
        }]),
    };
    let host = hosts.define_localhost(&spec, T0).unwrap();
    (hosts, host)
}

/// A sink whose clock is at the second that the test says.
struct Fixture {
    hosts: Arc<Hosts>,
    host: Arc<Host>,
    sink: HostSink,
    second: Arc<AtomicU64>,
}

fn fixture() -> Fixture {
    let (hosts, host) = localhost();
    let second = Arc::new(AtomicU64::new(T0.cast_unsigned()));
    let clock = second.clone();
    let sink = HostSink::with_clock(host.clone(), move || {
        let second = clock.load(Relaxed);
        Now {
            wall: second * 1_000_000,
            since_boot: second.cast_signed(),
        }
    });
    Fixture {
        hosts,
        host,
        sink,
        second,
    }
}

impl Fixture {
    fn at(&self, offset: Seconds) {
        self.second.store((T0 + offset).cast_unsigned(), Relaxed);
    }
    fn chart(&self, id: &str) -> Arc<Chart> {
        self.host.chart_by_id(id).unwrap()
    }
    /// The points of tier 0 after `T0` up to `T0 + until`; NaN is a gap.
    fn points(&self, chart: &str, dimension: &str, until: Seconds) -> Vec<(Seconds, f64)> {
        let dimension = self.chart(chart).dimension(dimension).unwrap();
        let metric = &dimension.metrics[0];
        let mut cursor = metric.query(T0 + 1, T0 + until, Priority::Synchronous);
        let mut points = Vec::new();
        while let Some(point) = cursor.next() {
            if point.end_time > T0 && point.end_time <= T0 + until {
                points.push((point.end_time - T0, point.sum));
            }
        }
        points
    }
}

fn assert_points(got: &[(Seconds, f64)], expected: &[(Seconds, f64)]) {
    assert_eq!(got.len(), expected.len(), "{got:?}");
    for (got, expected) in got.iter().zip(expected) {
        // samples are packed, and lose the last digits
        let same = got.0 == expected.0
            && ((got.1 - expected.1).abs() < 1e-9 || got.1.is_nan() && expected.1.is_nan());
        assert!(same, "{got:?} is not {expected:?}");
    }
}

fn chart_spec<'a>(id: &'a str, labels: &'a [Label]) -> ChartSpec<'a> {
    ChartSpec {
        type_id: "test",
        id,
        name: "",
        context: "test.context",
        family: "family",
        title: "Title",
        units: "units",
        plugin: "plugin",
        module: "module",
        priority: 10,
        kind: ChartType::Line,
        update_every: 1,
        labels,
    }
}

fn dimension_spec(id: &str, algorithm: Algorithm) -> DimensionSpec<'_> {
    DimensionSpec {
        id,
        name: "",
        algorithm,
        multiplier: 1,
        divisor: 1,
        hidden: false,
    }
}

const NAN: f64 = f64::NAN;

#[cfg(target_os = "linux")]
mod linux_modules;

#[test]
fn samples_come_back_with_gaps_rates_and_factors() {
    let f = fixture();
    let mut chart = f.sink.chart(&chart_spec("values", &[]));
    chart.add_dimension(&dimension_spec("gauge", Algorithm::Absolute));
    chart.add_dimension(&dimension_spec("rate", Algorithm::Incremental));
    chart.add_dimension(&DimensionSpec {
        multiplier: -8,
        divisor: 1000,
        ..dimension_spec("scaled", Algorithm::Absolute)
    });
    let reading = chart.reading(0);
    assert!(reading.get().is_nan());
    assert!(chart.reading(3).is_none());

    let samples = [
        [Some(10), Some(1000), Some(1000)],
        [Some(11), Some(1100), Some(2000)],
        [Some(12), Some(1300), Some(3000)],
        [None, None, Some(4000)],
        [Some(14), Some(2000), Some(5000)],
        [Some(15), Some(2500), Some(6000)],
    ];
    for (at, values) in (0..).zip(samples) {
        f.at(at);
        chart.update(&values).unwrap();
    }

    // the first update only starts the chart
    assert_points(
        &f.points("test.values", "gauge", 5),
        &[(1, 11.0), (2, 12.0), (3, NAN), (4, 14.0), (5, 15.0)],
    );
    // after a gap the model puts the whole increase into one point
    assert_points(
        &f.points("test.values", "rate", 5),
        &[(1, 100.0), (2, 200.0), (3, NAN), (4, 700.0), (5, 500.0)],
    );
    assert_points(
        &f.points("test.values", "scaled", 5),
        &[(1, -16.0), (2, -24.0), (3, -32.0), (4, -40.0), (5, -48.0)],
    );
    assert_eq!(reading.get(), 15.0);

    f.at(6);
    chart.update(&[None, Some(2600), None]).unwrap();
    assert!(reading.get().is_nan());
}

/// A collector does not run while the machine sleeps: its next sample is far from the last one.
#[test]
fn a_sleep_of_the_machine_is_a_gap_and_no_spike() {
    let f = fixture();
    let mut chart = f.sink.chart(&chart_spec("slept", &[]));
    chart.add_dimension(&dimension_spec("rate", Algorithm::Incremental));
    // 600 s asleep, in which the counter grew as in one second awake
    for (at, value) in [(0, 0), (1, 100), (2, 200), (602, 300), (603, 400)] {
        f.at(at);
        chart.update(&[Some(value)]).unwrap();
    }

    let points = f.points("test.slept", "rate", 603);
    let (before, rest) = points.split_at(2);
    assert_points(before, &[(1, 100.0), (2, 100.0)]);
    let (asleep, after) = rest.split_at(rest.len() - 2);
    assert!(asleep.iter().all(|point| point.1.is_nan()), "{asleep:?}");
    // the first point after the wake is the mean over the whole time
    assert_eq!(after[0].0, 602);
    assert!((after[0].1 - 100.0 / 600.0).abs() < 1e-3, "{after:?}");
    assert_points(&after[1..], &[(603, 100.0)]);
}

#[test]
fn counters_start_again() {
    let f = fixture();
    let mut chart = f.sink.chart(&chart_spec("restart", &[]));
    chart.add_dimension(&dimension_spec("gauge", Algorithm::Absolute));
    chart.add_dimension(&dimension_spec("rate", Algorithm::Incremental));
    for (at, value) in [(0, 100), (1, 200)] {
        f.at(at);
        chart.update(&[Some(value), Some(value)]).unwrap();
    }
    chart.restart_rates();
    for (at, value) in [(2, 7_000_000), (3, 7_000_050)] {
        f.at(at);
        chart.update(&[Some(value), Some(value)]).unwrap();
    }
    assert_points(
        &f.points("test.restart", "rate", 3),
        &[(1, 100.0), (2, NAN), (3, 50.0)],
    );
    assert_points(
        &f.points("test.restart", "gauge", 3),
        &[(1, 200.0), (2, 7_000_000.0), (3, 7_000_050.0)],
    );
}

#[test]
fn texts_are_cleaned_and_variables_set() {
    let f = fixture();
    let label = |name: &str, value: &str, kubernetes| Label {
        name: name.into(),
        value: value.into(),
        kubernetes,
    };
    let labels = [
        label("a label", "x=\"1\"", false),
        label("pod", "web", true),
    ];
    let spec = ChartSpec {
        title: "A \"title\"\nof two lines",
        name: "the name",
        family: "",
        context: "",
        ..chart_spec("an id", &labels)
    };
    let mut chart = f.sink.chart(&spec);
    chart.add_dimension(&DimensionSpec {
        name: "a \"name\"",
        hidden: true,
        ..dimension_spec("first", Algorithm::Absolute)
    });
    chart.set_variable("The Max", 5.0);
    f.sink.host_variable("cpus", 8.0);

    let model = f.chart("test.an id");
    let info = model.info().clone();
    assert_eq!(&*info.name, "test.the_name");
    assert_eq!(&*info.title, "A 'title' of two lines");
    assert_eq!(&*info.family, "test");
    assert_eq!(&*info.context, "test.an id");
    assert_eq!((&*info.plugin, &*info.module), ("plugin", "module"));
    let known = model.labels();
    assert_eq!(known.get("a_label").map(|v| &**v), Some("x:_1_"));
    assert_eq!(known.get("pod").map(|v| &**v), Some("web"));
    assert_eq!(known.get("_collect_plugin").map(|v| &**v), Some("plugin"));
    let source = |name| known.iter().find(|l| &*l.name == name).unwrap().source;
    assert_eq!(source("pod"), LabelSource::K8S);
    assert_eq!(source("a_label"), LabelSource::AUTO);
    let dimension = model.dimension("first").unwrap();
    assert_eq!(&*dimension.info().name, "a 'name'");
    assert!(dimension.flags().contains(DimensionFlags::META_HIDDEN));
    assert_eq!(model.variables.get("The_Max"), Some(5.0));
    assert!(model.flags().contains(ChartFlags::UPSTREAM_SEND_VARIABLES));
    assert_eq!(f.host.variables.get("cpus"), Some(8.0));

    // described again: the labels of the module are replaced, those of the model stay
    let labels = [label("device", "eth0", false)];
    chart.describe(&ChartSpec {
        title: "Other",
        priority: 20,
        update_every: 0,
        labels: &labels,
        ..spec
    });
    let info = model.info().clone();
    assert_eq!((&*info.title, info.priority), ("Other", 20));
    let known = model.labels();
    assert_eq!(known.get("pod"), None);
    assert_eq!(known.get("device").map(|v| &**v), Some("eth0"));
    assert!(known.get("_collect_module").is_some());

    chart.describe_dimension(0, &dimension_spec("first", Algorithm::Incremental));
    let info = dimension.info().clone();
    assert_eq!(&*info.name, "first");
    assert_eq!(info.algorithm, Algorithm::Incremental);
    assert!(!info.hidden);
}

#[test]
fn retirement_and_revival() {
    let f = fixture();
    let spec = chart_spec("life", &[]);
    let create = || {
        let mut chart = f.sink.chart(&spec);
        chart.add_dimension(&dimension_spec("a", Algorithm::Absolute));
        chart.add_dimension(&dimension_spec("b", Algorithm::Absolute));
        chart
    };
    let mut chart = create();
    for at in 0..3 {
        f.at(at);
        chart.update(&[Some(at), Some(at)]).unwrap();
    }
    let model = f.chart("test.life");
    let b = model.dimension("b").unwrap();
    chart.retain_dimensions(&[true, false]);
    assert!(b.flags().contains(DimensionFlags::OBSOLETE));
    f.at(3);
    chart.update(&[Some(3)]).unwrap();
    assert!(b.flags().contains(DimensionFlags::OBSOLETE));

    chart.add_dimension(&dimension_spec("b", Algorithm::Absolute));
    assert!(!b.flags().contains(DimensionFlags::OBSOLETE));
    f.at(4);
    chart.update(&[Some(4), Some(4)]).unwrap();
    // the history goes on in the same metric
    assert_points(
        &f.points("test.life", "b", 4),
        &[(1, 1.0), (2, 2.0), (3, NAN), (4, 4.0)],
    );

    chart.obsolete();
    assert!(model.flags().contains(ChartFlags::OBSOLETE));
    let mut chart = create();
    assert!(!model.flags().contains(ChartFlags::OBSOLETE));
    f.at(5);
    chart.update(&[Some(5), Some(5)]).unwrap();
    assert_eq!(f.points("test.life", "a", 5).last(), Some(&(5, 5.0)));

    assert!(model.remove());
    f.at(6);
    assert_eq!(chart.update(&[Some(6), Some(6)]), Err(Gone));
    // a removed chart is not brought back by its old sink
    chart.describe(&spec);
    assert!(f.host.chart_by_id("test.life").is_none());
    let mut chart = create();
    assert_eq!(chart.update(&[Some(6), Some(6)]), Ok(()));

    // a dimension removed by others
    let model = f.chart("test.life");
    model.set_dimension_obsolete(&model.dimension("a").unwrap());
    // long after, the cleanup removes it
    assert_eq!(f.hosts.clean_up(4_000_000_000).dimensions, 1);
    f.at(7);
    assert_eq!(chart.update(&[Some(7), Some(7)]), Err(Gone));

    let mut chart = create();
    f.chart("test.life").end_collection();
    assert_eq!(chart.update(&[Some(8), Some(8)]), Err(Gone));
    let mut chart = create();
    assert_eq!(chart.update(&[Some(8), Some(8)]), Err(Gone));
}

/// `cargo test --release -p nd-collect cost_of_an_update -- --ignored --nocapture`
#[test]
#[ignore = "a measurement, not a test"]
fn cost_of_an_update() {
    const UPDATES: u32 = 200_000;
    for dimensions in [1, 10, 100] {
        let f = fixture();
        let mut chart = f.sink.chart(&chart_spec("cost", &[]));
        for at in 0..dimensions {
            let id = format!("dimension{at}");
            chart.add_dimension(&dimension_spec(&id, Algorithm::Incremental));
        }
        let mut values = vec![Some(0_i64); dimensions];
        let mut best = f64::INFINITY;
        let mut second = 0;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            for _ in 0..UPDATES {
                f.at(second);
                values.iter_mut().for_each(|v| *v = Some(second * 100));
                chart.update(&values).unwrap();
                second += 1;
            }
            let each = started.elapsed().as_secs_f64() / f64::from(UPDATES);
            best = best.min(each * 1e9);
        }
        println!(
            "{dimensions:>3} dimensions: {best:.0} ns per update, {:.0} ns per dimension",
            best / dimensions as f64
        );
    }
}
