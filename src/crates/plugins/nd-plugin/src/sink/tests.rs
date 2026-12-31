// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{Mutex, PoisonError};

use nd_collect_framework::Stop;
use nd_plugin_test::TestDaemon;
use nd_text::split::{Delimiters, split};

use super::*;

/// What went to the daemon, one entry for each write.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<String>>>);

impl Write for Written {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.push(String::from_utf8(bytes.to_vec()).unwrap());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Bench {
    sink: Arc<PluginSink>,
    written: Written,
    daemon: TestDaemon,
}

impl Bench {
    fn new() -> Self {
        let written = Written::default();
        let output = Output::new(written.clone(), Arc::<Stop>::default());
        Self {
            sink: PluginSink::new(output, 5),
            written,
            daemon: TestDaemon::new(),
        }
    }
    /// The one write of a tick.
    fn tick(&self) -> String {
        self.sink.end_of_tick();
        let mut all = self.written.0.lock().unwrap();
        assert!(all.len() <= 1, "{all:?}");
        let text = all.pop().unwrap_or_default();
        self.daemon.clone().write_all(text.as_bytes()).unwrap();
        text
    }
}

const SPEC: ChartSpec<'static> = ChartSpec {
    type_id: "disk",
    id: "sda \"x\"",
    name: "",
    context: "disk.io",
    family: "sda",
    title: "I/O of\n\"sda\"",
    units: "KiB/s",
    plugin: "x.plugin",
    module: "io",
    priority: 2000,
    kind: ChartType::Area,
    update_every: 0,
    labels: &[],
};

const READS: DimensionSpec<'static> = DimensionSpec {
    id: "reads",
    name: "",
    algorithm: Algorithm::Incremental,
    multiplier: 1,
    divisor: 1024,
    hidden: false,
};

const FREE: DimensionSpec<'static> = DimensionSpec {
    id: "free",
    name: "not used",
    algorithm: Algorithm::Absolute,
    multiplier: -2,
    divisor: 1,
    hidden: true,
};

const CHART: &str =
    "CHART \"disk.sda 'x'\" \"\" \"I/O of 'sda'\" \"KiB/s\" \"sda\" \"disk.io\" \"area\" 2000 5";

/// The words of a line, however many spaces there are.
fn words(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(words).collect()
}

#[test]
fn a_chart_is_defined_with_its_first_samples() {
    let bench = Bench::new();
    let labels = [Label {
        name: "device".into(),
        value: "a \"b\"".into(),
        kubernetes: false,
    }];
    let mut chart = bench.sink.chart(&ChartSpec {
        labels: &labels,
        ..SPEC
    });
    chart.add_dimension(&READS);
    chart.add_dimension(&FREE);
    assert_eq!(bench.tick(), "");
    chart.set_variable("size", 1.5);
    chart.update(&[Some(7), None]).unwrap();
    let first = lines(&bench.tick());
    assert!(first[0].starts_with(CHART), "{first:?}");
    assert!(first[0].ends_with("\"x.plugin\" \"io\""), "{first:?}");
    assert_eq!(first[1], "CLABEL \"device\" \"a 'b'\" 1");
    assert_eq!(first[2], "CLABEL_COMMIT");
    assert!(first[3].starts_with("DIMENSION \"reads\" \"\" \"incremental\" 1 1024"));
    assert!(first[4].starts_with("DIMENSION \"free\" \"not used\" \"absolute\" -2 1"));
    assert!(first[4].contains("hidden"));
    assert_eq!(first[5], "BEGIN \"disk.sda 'x'\" 0");
    assert!(first[6].starts_with("VARIABLE CHART size = 1.5"));
    assert_eq!(first[7..], ["SET \"reads\" = 7", "END"]);

    chart.update(&[Some(8), Some(-3)]).unwrap();
    assert_eq!(
        bench.tick(),
        "BEGIN \"disk.sda 'x'\" 0\nSET \"reads\" = 8\nSET \"free\" = -3\nEND\n"
    );
}

#[test]
fn dimensions_and_charts_end() {
    let bench = Bench::new();
    let mut chart = bench.sink.chart(&SPEC);
    chart.add_dimension(&READS);
    chart.add_dimension(&FREE);
    chart.update(&[Some(1), Some(2)]).unwrap();
    bench.tick();

    chart.retain_dimensions(&[false, true]);
    chart.update(&[Some(3)]).unwrap();
    let text = lines(&bench.tick());
    let gone = text.iter().find(|line| line.starts_with("DIMENSION"));
    let gone = gone.unwrap();
    assert!(gone.contains("\"reads\"") && gone.contains("obsolete"));
    assert!(text.contains(&"SET \"free\" = 3".into()));

    chart.add_dimension(&READS);
    chart.update(&[Some(3), Some(9)]).unwrap();
    let text = bench.tick();
    assert!(text.contains("DIMENSION \"reads\"") && !text.contains("obsolete"));

    chart.obsolete();
    let text = lines(&bench.tick());
    assert_eq!(text.len(), 1);
    assert!(text[0].starts_with(CHART) && text[0].contains("obsolete"));

    // one that the daemon never heard of
    bench.sink.chart(&SPEC).obsolete();
    assert_eq!(bench.tick(), "");
}

/// `free` never has a sample in between: then a chart is not updated.
#[test]
fn a_dimension_that_leaves_twice_is_gone() {
    const ID: &str = "disk.sda 'x'";
    let bench = Bench::new();
    let mut chart = bench.sink.chart(&SPEC);
    chart.add_dimension(&FREE);
    chart.add_dimension(&READS);
    chart.update(&[Some(1), Some(1)]).unwrap();
    bench.tick();
    let is_gone = || !bench.daemon.dimensions(ID).contains(&"reads".into());
    assert!(!is_gone());

    for _ in 0..2 {
        chart.retain_dimensions(&[true, false]);
        bench.tick();
        assert!(is_gone());
        chart.add_dimension(&READS);
    }
    chart.retain_dimensions(&[true, false]);
    chart.update(&[Some(2)]).unwrap();
    bench.tick();
    assert!(is_gone());

    // the daemon heard of it only as a gap, and then it changed
    let mut chart = bench.sink.chart(&SPEC);
    chart.add_dimension(&FREE);
    chart.add_dimension(&READS);
    chart.update(&[Some(3), None]).unwrap();
    bench.tick();
    assert!(!is_gone());
    chart.describe_dimension(1, &READS);
    chart.retain_dimensions(&[true, false]);
    bench.tick();
    assert!(is_gone());
}

#[test]
fn a_new_description_is_sent_with_the_next_samples() {
    let bench = Bench::new();
    let mut chart = bench.sink.chart(&SPEC);
    chart.add_dimension(&READS);
    chart.update(&[Some(1)]).unwrap();
    bench.tick();
    chart.describe(&ChartSpec {
        family: "other",
        ..SPEC
    });
    chart.update(&[Some(2)]).unwrap();
    let text = bench.tick();
    assert!(text.starts_with("CHART") && text.contains("\"other\""));
    assert!(!text.contains("DIMENSION"));
}

#[test]
fn a_replaced_counter_goes_on() {
    let bench = Bench::new();
    let mut chart = bench.sink.chart(&SPEC);
    chart.add_dimension(&READS);
    chart.add_dimension(&FREE);
    let set = |chart: &mut dyn ChartSink, values: [i64; 2]| {
        chart.update(&values.map(Some)).unwrap();
        let text = bench.tick();
        let sent = text.lines().filter_map(|line| line.split_once(" = "));
        sent.map(|(_, value)| value.parse().unwrap())
            .collect::<Vec<i64>>()
    };
    assert_eq!(set(&mut *chart, [100, 5]), [100, 5]);
    chart.restart_rates();
    assert_eq!(set(&mut *chart, [10, 6]), [100, 6]);
    assert_eq!(set(&mut *chart, [15, 7]), [105, 7]);
}

#[test]
fn others_read_what_the_daemon_stores() {
    let bench = Bench::new();
    let mut chart = bench.sink.chart(&SPEC);
    let part = |id| DimensionSpec {
        id,
        algorithm: Algorithm::PercentOfAbsoluteRow,
        ..READS
    };
    let counted = |id| DimensionSpec {
        id,
        algorithm: Algorithm::PercentOfIncrementalRow,
        ..READS
    };
    for spec in [
        FREE,
        part("a"),
        part("b"),
        counted("c"),
        counted("d"),
        READS,
    ] {
        chart.add_dimension(&spec);
    }
    let readings: Vec<_> = (0..6).map(|at| chart.reading(at)).collect();
    assert!(chart.reading(6).is_none() && readings[0].get().is_nan());
    chart
        .update(&[Some(2), Some(1), Some(3), Some(10), Some(10), Some(0)])
        .unwrap();
    let now = || readings.iter().map(Reading::get).collect::<Vec<f64>>();
    assert_eq!(now()[..3], [-4.0, 25.0, 75.0]);
    assert!(now()[3..].iter().all(|value| value.is_nan()));
    std::thread::sleep(std::time::Duration::from_millis(20));
    chart
        .update(&[None, Some(0), Some(0), Some(11), Some(13), Some(2048)])
        .unwrap();
    let last = now();
    assert!(last[0].is_nan());
    assert_eq!(last[1..5], [0.0, 0.0, 25.0, 75.0]);
    assert!(last[5] > 0.0 && last[5] <= 100.0, "2 KiB in 20 ms or more");
}

/// The words of a line, as the daemon reads them.
fn read(line: &str) -> Vec<String> {
    let mut line = line.as_bytes().to_vec();
    let words = split(&mut line, Delimiters::Pluginsd, 32).into_iter();
    words
        .map(|word| String::from_utf8(word.to_vec()).unwrap())
        .collect()
}

#[test]
fn the_daemon_reads_names_with_any_byte() {
    for (name, expected) in [
        ("a b=c", "a b=c"),
        ("dev-disk\\x2dby.mount", "dev-disk\\x2dby.mount"),
        ("ends\\", "ends/"),
        ("two\\\\", "two\\\\"),
        ("three\\\\\\", "three\\\\/"),
        ("a\\\"b", "a\\'b"),
        ("it's \"x\"", "it's 'x'"),
        ("'", "'"),
        ("tab\tline\nreturn\r\u{1}", "tab line return  "),
        ("\u{e9}\u{4e2d}", "\u{e9}\u{4e2d}"),
    ] {
        let bench = Bench::new();
        let mut chart = bench.sink.chart(&ChartSpec {
            id: name,
            title: name,
            labels: &[Label {
                name: "of".into(),
                value: name.into(),
                kubernetes: false,
            }],
            ..SPEC
        });
        chart.add_dimension(&DimensionSpec {
            id: name,
            name,
            ..FREE
        });
        chart.update(&[Some(5)]).unwrap();
        let text = bench.tick();
        let lines: Vec<_> = text.lines().map(read).collect();
        let id = format!("disk.{expected}");
        let id = id.as_str();
        assert_eq!(lines[0][1..4], [id, "", expected]);
        assert_eq!(lines[1], ["CLABEL", "of", expected, "1"]);
        assert_eq!(lines[2], ["CLABEL_COMMIT"]);
        assert_eq!(lines[3][1..5], [expected, expected, "absolute", "-2"]);
        assert_eq!(lines[4], ["BEGIN", id, "0"]);
        assert_eq!(lines[5], ["SET", expected, "5"]);
        assert_eq!(lines.len(), 7);
    }
}

/// Anybody can start a process with such a name.
#[test]
fn long_names_end_nothing_and_stay_apart() {
    let bench = Bench::new();
    let long = "\u{e9}".repeat(100_000);
    for end in ["one", "two"] {
        let name = format!("{long}{end}");
        let mut chart = bench.sink.chart(&ChartSpec {
            type_id: "app",
            id: &name,
            name: &name,
            context: &name,
            family: &name,
            title: &name,
            labels: &[Label {
                name: format!("n{name}"),
                value: name.clone(),
                kubernetes: false,
            }],
            ..SPEC
        });
        for dimension in ["a", "b"] {
            let id = format!("{name}{dimension}");
            chart.add_dimension(&DimensionSpec {
                id: &id,
                name: &id,
                ..FREE
            });
        }
        chart.update(&[Some(1), Some(2)]).unwrap();
        bench.tick();
        chart.update(&[Some(3), Some(4)]).unwrap();
        bench.tick();
    }
    let charts = bench.daemon.charts();
    assert_eq!((charts.len(), bench.daemon.collections()), (2, 4));
    for id in charts {
        let chart = bench.daemon.chart(&id).unwrap();
        assert_eq!(chart.dimensions().len(), 2);
    }
}
