// SPDX-License-Identifier: GPL-3.0-or-later
//! `record SECONDS [SECTION NAME VALUE]...` runs all modules on this host and prints what they collected, and the tables
//! of their Functions, as JSON. Counters are recorded as their increase in the last sample, which is the rate when samples
//! are a second apart. `tools/compare_charts.py` compares it with the C daemon. `record cost` measures the layer and the
//! modules, with the options given.

use std::{hint::black_box, path::PathBuf, sync::Arc, time::Duration, time::Instant};

use nd_collect::{
    Attribute, ChartDef, ChartSink, ChartSpec, Cx, DimensionSpec, Gone, Instance, KeptFile,
    MemoryOptions, Reading, Recorder, Setup, Sink, Start, Tick, Value, dim, modules, start,
};
use serde_json::json;

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (first, options) = arguments.split_first().expect("seconds or cost");
    let options = options.as_chunks::<3>().0.iter();
    let options = options.map(|[section, name, value]| (&**section, &**name, &**value));
    let options = MemoryOptions::new(options);
    if first == "cost" {
        cost(options);
        return;
    }
    let seconds = first.parse().expect("seconds");
    let setup = Setup::new(options.clone(), PathBuf::new(), 1);
    let recorder = Recorder::new();
    let running = start(modules::ALL, &setup, Arc::new(Rates(recorder.clone())));
    std::thread::sleep(Duration::from_secs(seconds));
    let late = running.stop(Duration::from_secs(5));
    assert!(late.is_empty(), "still running: {late:?}");

    let charts = recorder.charts();
    let charts = charts.iter().filter(|(_, chart)| !chart.obsolete);
    let charts: serde_json::Map<_, _> = charts
        .map(|(id, chart)| {
            let dimensions: Vec<_> = chart
                .dimensions
                .iter()
                .map(|d| {
                    json!({
                        "id": d.id, "name": d.name, "algorithm": d.algorithm.name(), "multiplier": d.multiplier,
                        "divisor": d.divisor, "hidden": d.hidden, "value": d.value,
                    })
                })
                .collect();
            let labels: serde_json::Map<_, _> =
                chart.labels.iter().map(|l| (l.name.clone(), json!(l.value))).collect();
            let variables: serde_json::Map<_, _> =
                chart.variables.iter().map(|(name, value)| (name.clone(), json!(value))).collect();
            let about = json!({
                "name": chart.name, "context": chart.context, "family": chart.family, "title": chart.title,
                "units": chart.units, "plugin": chart.plugin, "module": chart.module,
                "priority": chart.priority, "type": chart.kind.name(), "update_every": chart.update_every,
                "dimensions": dimensions, "labels": labels, "variables": variables,
            });
            (id.clone(), about)
        })
        .collect();
    let table = setup.shared.network_interfaces.table("compare", 1, 0);
    let table: serde_json::Value = serde_json::from_slice(&table).expect("JSON");
    let functions = json!({"network-interfaces": table});
    println!(
        "{}",
        json!({"charts": charts, "options": options.entries(), "functions": functions})
    );
}

/// Records the increase of counters in place of the counters.
struct Rates(Arc<Recorder>);
struct RatesOfChart {
    chart: Box<dyn ChartSink>,
    /// For each dimension, whether it is a counter, and its last sample.
    counters: Vec<(bool, Option<i64>)>,
}

impl Sink for Rates {
    fn chart(&self, spec: &ChartSpec<'_>) -> Box<dyn ChartSink> {
        Box::new(RatesOfChart {
            chart: Sink::chart(&*self.0, spec),
            counters: Vec::new(),
        })
    }
    fn host_variable(&self, name: &str, value: f64) {
        Sink::host_variable(&*self.0, name, value);
    }
}

impl ChartSink for RatesOfChart {
    fn describe(&mut self, spec: &ChartSpec<'_>) {
        self.chart.describe(spec);
    }
    fn add_dimension(&mut self, spec: &DimensionSpec<'_>) {
        self.counters
            .push((spec.algorithm.name() == "incremental", None));
        self.chart.add_dimension(spec);
    }
    fn describe_dimension(&mut self, position: usize, spec: &DimensionSpec<'_>) {
        self.chart.describe_dimension(position, spec);
    }
    fn remove_dimension(&mut self, position: usize) {
        self.counters.remove(position);
        self.chart.remove_dimension(position);
    }
    fn set_variable(&mut self, name: &str, value: f64) {
        self.chart.set_variable(name, value);
    }
    fn update(&mut self, values: &[Option<i64>]) -> Result<(), Gone> {
        let each = values.iter().zip(&mut self.counters);
        let rates = each.map(|(value, (counter, last))| {
            if !*counter {
                return *value;
            }
            let before = std::mem::replace(last, *value);
            Some(value.as_ref()?.wrapping_sub(before?))
        });
        self.chart.update(&rates.collect::<Vec<_>>())
    }
    fn restart_rates(&mut self) {
        self.counters.iter_mut().for_each(|(_, last)| *last = None);
        self.chart.restart_rates();
    }
    fn reading(&self, position: usize) -> Reading {
        self.chart.reading(position)
    }
    fn obsolete(self: Box<Self>) {
        self.chart.obsolete();
    }
}

/// Takes samples and forgets them.
struct Nothing;
impl Sink for Nothing {
    fn chart(&self, _: &ChartSpec<'_>) -> Box<dyn ChartSink> {
        Box::new(Self)
    }
    fn host_variable(&self, _: &str, _: f64) {}
}
impl ChartSink for Nothing {
    fn describe(&mut self, _: &ChartSpec<'_>) {}
    fn add_dimension(&mut self, _: &DimensionSpec<'_>) {}
    fn describe_dimension(&mut self, _: usize, _: &DimensionSpec<'_>) {}
    fn remove_dimension(&mut self, _: usize) {}
    fn set_variable(&mut self, _: &str, _: f64) {}
    fn update(&mut self, values: &[Option<i64>]) -> Result<(), Gone> {
        black_box(values);
        Ok(())
    }
    fn restart_rates(&mut self) {}
    fn reading(&self, _: usize) -> Reading {
        Reading::NONE
    }
    fn obsolete(self: Box<Self>) {}
}

static TEN: [ChartDef<[u64; 10]>; 1] = [ChartDef {
    type_id: "cost",
    id: "ten",
    family: "cost",
    title: "Ten",
    units: "events/s",
    dims: &[
        dim("0").incremental(|s| Value::from(s[0])),
        dim("1").incremental(|s| Value::from(s[1])),
        dim("2").incremental(|s| Value::from(s[2])),
        dim("3").incremental(|s| Value::from(s[3])),
        dim("4").incremental(|s| Value::from(s[4])),
        dim("5").incremental(|s| Value::from(s[5])),
        dim("6").incremental(|s| Value::from(s[6])),
        dim("7").incremental(|s| Value::from(s[7])),
        dim("8").incremental(|s| Value::from(s[8])),
        dim("9").incremental(|s| Value::from(s[9])),
    ],
    ..ChartDef::LINE
}];

fn measure(what: &str, per: u32, mut work: impl FnMut()) {
    let first = Instant::now();
    work();
    // about a tenth of a second for each try, however long the work takes
    let fit = Duration::from_millis(100).as_nanos() / first.elapsed().as_nanos().max(1);
    let rounds = u32::try_from(fit).unwrap_or(u32::MAX).clamp(10, 200_000);
    // the best of five, since other programs run too
    let once = || {
        let start = Instant::now();
        (0..rounds).for_each(|_| work());
        start.elapsed() / rounds
    };
    let best = std::iter::repeat_with(once)
        .take(5)
        .min()
        .unwrap_or_default();
    println!("{what}: {:?}", best / per);
}

fn cost(options: Arc<MemoryOptions>) {
    let setup = Setup::new(options, PathBuf::new(), 1);
    let sink: Arc<dyn Sink> = Arc::new(Nothing);
    let cx = Cx {
        sink: &*sink,
        tick: Tick::read(1),
    };
    let table = setup.env(&modules::ALL[0]).table(&TEN);
    let mut charts = table.charts(Instance::default());
    let mut sample = [1; 10];
    measure("a sample, in charts of ten", 10, || {
        sample[0] += 1;
        charts.update(&cx, black_box(&sample));
    });
    for path in ["/proc/loadavg", "/proc/meminfo", "/proc/net/dev"] {
        let mut file = KeptFile::open(path).expect("the file");
        measure(&format!("reading {path}, kept open"), 1, || {
            black_box(file.read().expect("the content"));
        });
    }
    for keep in [false, true] {
        let mut file = Attribute::new("/sys/class/net/lo/mtu").keep_open(keep);
        measure(&format!("an attribute, kept open: {keep}"), 1, || {
            black_box(file.number(Duration::ZERO));
        });
    }
    for module in modules::ALL {
        let Start::Module(start) = module.start else {
            continue;
        };
        match start(&setup.env(module)) {
            Ok(mut module_) => {
                // virtual interfaces are charted only after a delay
                module_.collect(&cx).expect("a sample");
                let mut later = cx;
                later.tick.uptime += Duration::from_secs(600);
                measure(&format!("module {}", module.name), 1, || {
                    module_.collect(&later).expect("a sample");
                });
            }
            Err(error) => println!("module {}: {error}", module.name),
        }
    }
}
