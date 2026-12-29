// SPDX-License-Identifier: GPL-3.0-or-later
//! `record SECONDS [SECTION NAME VALUE]...` runs all modules on this host and prints what they collected, as JSON: the
//! charts, for each dimension the points that the data model stored of it, and the tables of the Functions as they were at
//! each of the last [`SNAPSHOTS`] seconds. `tools/compare_charts.py` compares it with the C daemon. `record cost` measures
//! the layer and the modules, with the options given. `NETDATA_HOST_PREFIX` makes the modules read a tree of files.

use std::{
    hint::black_box,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use nd_base::{DbMode, Seconds};
use nd_collect::{
    Attribute, ChartDef, ChartSink, ChartSpec, Cx, DimensionSpec, Gone, HostSink, Instance,
    KeptFile, MemoryOptions, Reading, Recorder, Setup, Sink, Start, Tick, Value, dim, functions,
    functions::{BlockDevicesTable, MountPointsTable},
    modules,
    modules::network_protocols::{Reader, Sample, reply},
    start,
};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{Backfill, Host, HostSpec, HostTier, Hosts, Settings};
use nd_storage::Priority;
use nd_system_info::SystemInfo;
use serde_json::{Value as Json, json};

/// The tables of the Functions are taken in each of this many last seconds.
const SNAPSHOTS: u64 = 45;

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
    let seconds: u64 = first.parse().expect("seconds");
    let prefix = std::env::var_os("NETDATA_HOST_PREFIX").map_or_else(PathBuf::new, PathBuf::from);
    let setup = Setup::new(options.clone(), prefix, 1);
    let recorder = Recorder::new();
    let started = now_seconds();
    let (_hosts, host) = model(seconds, started);
    let sink = Tee {
        about: recorder.clone(),
        model: HostSink::new(host.clone()),
    };
    let running = start(modules::ALL, &setup, Arc::new(sink));

    let mut protocols = Reader::new(&setup.host_prefix);
    let clock = Instant::now();
    let mut tables = serde_json::Map::new();
    for second in 1..=seconds {
        std::thread::sleep(Duration::from_secs(second).saturating_sub(clock.elapsed()));
        let sample = protocols.sample(|| clock.elapsed());
        if second + SNAPSHOTS > seconds {
            for (name, table) in snapshot(&setup, &sample) {
                let all = tables.entry(name).or_insert_with(|| json!([]));
                all.as_array_mut().expect("a list").push(table);
            }
        }
    }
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
                        "divisor": d.divisor, "hidden": d.hidden, "points": points(&host, id, &d.id, started),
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
    println!(
        "{}",
        json!({"charts": charts, "options": options.entries(), "functions": tables})
    );
}

fn now_seconds() -> Seconds {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs().cast_signed())
}

/// A data model that keeps the whole run, so that rates and percentages are what the daemon would store.
fn model(seconds: u64, now: Seconds) -> (Arc<Hosts>, Arc<Host>) {
    let hosts = Hosts::new(
        Settings {
            gap_when_lost: 3,
            backfill: Backfill::New,
            cleanup_obsolete_charts_after: 3600,
            cleanup_orphan_hosts_after: 3600,
            cleanup_ephemeral_hosts_after: 0,
        },
        Arc::new(()),
    );
    let history = u32::try_from(seconds)
        .unwrap_or(u32::MAX)
        .saturating_add(60);
    let engine = Arc::new(MemTier::new(MemoryMode::Alloc, history, 1));
    let spec = HostSpec {
        machine_guid: "11111111-1111-1111-1111-111111111111",
        hostname: "compare",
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
        history,
        tiers: Box::new([HostTier {
            engine,
            grouping: 1,
        }]),
    };
    let host = hosts.define_localhost(&spec, now).expect("the host");
    (hosts, host)
}

/// What was stored of a dimension since `after`, as `[time, value]`; a gap has no value.
fn points(host: &Host, chart: &str, dimension: &str, after: Seconds) -> Vec<Json> {
    let found = host.chart_by_id(chart).and_then(|c| c.dimension(dimension));
    let Some(dimension) = found else {
        return Vec::new();
    };
    let Some(metric) = dimension.metrics.first() else {
        return Vec::new();
    };
    let now = now_seconds();
    let mut cursor = metric.query(after, now, Priority::Synchronous);
    let mut points = Vec::new();
    while let Some(point) = cursor.next() {
        if point.end_time > after && point.end_time <= now {
            let value = point.sum.is_finite().then_some(point.sum);
            points.push(json!([point.end_time, value]));
        }
    }
    points
}

/// Every Function as it answers now.
fn snapshot(setup: &Setup, protocols: &Sample) -> [(&'static str, Json); 6] {
    let parse = |table: &[u8]| -> Json { serde_json::from_slice(table).expect("JSON") };
    let now = now_seconds();
    let interfaces = &setup.shared.network_interfaces;
    let disks = BlockDevicesTable::read(setup).to_json("compare", now);
    let mounts = MountPointsTable::read(setup).to_json("compare", now);
    let cgroups = |services| parse(&functions::cgroups_table(setup, services, "compare", now));
    [
        (
            "network-interfaces",
            parse(&interfaces.table("compare", 1, now)),
        ),
        ("block-devices", parse(&disks)),
        ("mount-points", parse(&mounts)),
        ("network-protocols", parse(&reply(protocols, false).body)),
        ("containers-vms", cgroups(false)),
        ("systemd-services", cgroups(true)),
    ]
}

/// Describes the charts to the recorder and feeds them to the data model.
struct Tee {
    about: Arc<Recorder>,
    model: HostSink,
}
struct TeeChart {
    about: Box<dyn ChartSink>,
    model: Box<dyn ChartSink>,
}

impl Sink for Tee {
    fn chart(&self, spec: &ChartSpec<'_>) -> Box<dyn ChartSink> {
        Box::new(TeeChart {
            about: Sink::chart(&*self.about, spec),
            model: self.model.chart(spec),
        })
    }
    fn host_variable(&self, name: &str, value: f64) {
        Sink::host_variable(&*self.about, name, value);
        self.model.host_variable(name, value);
    }
}

impl ChartSink for TeeChart {
    fn describe(&mut self, spec: &ChartSpec<'_>) {
        self.about.describe(spec);
        self.model.describe(spec);
    }
    fn add_dimension(&mut self, spec: &DimensionSpec<'_>) {
        self.about.add_dimension(spec);
        self.model.add_dimension(spec);
    }
    fn describe_dimension(&mut self, position: usize, spec: &DimensionSpec<'_>) {
        self.about.describe_dimension(position, spec);
        self.model.describe_dimension(position, spec);
    }
    fn remove_dimension(&mut self, position: usize) {
        self.about.remove_dimension(position);
        self.model.remove_dimension(position);
    }
    fn set_variable(&mut self, name: &str, value: f64) {
        self.about.set_variable(name, value);
        self.model.set_variable(name, value);
    }
    fn update(&mut self, values: &[Option<i64>]) -> Result<(), Gone> {
        self.about.update(values)?;
        self.model.update(values)
    }
    fn restart_rates(&mut self) {
        self.about.restart_rates();
        self.model.restart_rates();
    }
    fn reading(&self, position: usize) -> Reading {
        // the Functions show rates, which only the model has
        self.model.reading(position)
    }
    fn obsolete(self: Box<Self>) {
        self.about.obsolete();
        self.model.obsolete();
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
