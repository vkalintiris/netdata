// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, atomic::Ordering::Relaxed},
    time::Duration,
};

use nd_base::{Algorithm, ChartType, DbMode};
use nd_collect::{Cx, Instance, Recorded, Recorder, Tick};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{Host, HostSpec, HostTier, Hosts, Replicating, Settings};
use nd_stream_proto::handshake::HandshakeReason;
use nd_sys::{ProcessMemory, Thread};
use nd_system_info::SystemInfo;

use super::{process::Source, *};

const T0: i64 = 1_700_000_000;
const LOCAL: &str = "11111111-1111-1111-1111-111111111111";
const CHILD: &str = "22222222-2222-2222-2222-222222222222";
const ARCHIVED: &str = "33333333-3333-3333-3333-333333333333";

/// What a C daemon answered in `/api/v1/charts`, a parent and a child of it, with `[pulse] extended = yes`, of the charts
/// that are made here. `netdata.streaming_info_failed_outbound` is not: streaming does not count those requests.
const C_CHARTS: &str = include_str!("testdata/charts-c.tsv");

fn spec<'a>(guid: &'a str, hostname: &'a str) -> HostSpec<'a> {
    let engine = Arc::new(MemTier::new(MemoryMode::Alloc, 3600, 1));
    HostSpec {
        machine_guid: guid,
        hostname,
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
    }
}

/// Localhost, a child that is connected and one that is only in the database.
fn hosts() -> (Arc<Hosts>, Arc<Host>, Arc<Host>) {
    let hosts = Hosts::new(Settings::default(), Arc::new(()));
    let local = hosts.define_localhost(&spec(LOCAL, "here"), T0).unwrap();
    let child = hosts
        .define_host(&spec(CHILD, "there"), T0)
        .unwrap()
        .clone();
    hosts
        .define_archived_host(&spec(ARCHIVED, "gone"), Default::default(), T0, T0)
        .unwrap();
    (hosts, local, child)
}

struct Fake {
    session: Option<ChildSession>,
    bytes: u64,
    refused: Refused,
}

impl Streaming for Fake {
    fn is_parent(&self) -> bool {
        true
    }
    fn is_child(&self) -> bool {
        true
    }
    fn child(&self, host: &Host) -> Option<Child> {
        (&*host.machine_guid_text.to_string() == CHILD).then_some(Child {
            bytes_in: self.bytes,
            bytes_out: self.bytes / 10,
            refused: self.refused,
            session: self.session,
        })
    }
    fn parent(&self, host: &Host) -> Option<ParentLink> {
        host.is_localhost.then_some(ParentLink {
            state: Some(Outbound::Running),
            connections: 2,
            bytes_sent: 500,
        })
    }
    fn inbound_endings(&self) -> (u64, Vec<(HandshakeReason, u64)>) {
        (7, vec![(HandshakeReason(-4), 2), (HandshakeReason(-13), 3)])
    }
    fn outbound_endings(&self) -> Vec<(HandshakeReason, u64)> {
        vec![(HandshakeReason(-99), 1)]
    }
}

/// A child begins to stream. Gives the id of the connection.
fn attach(hosts: &Arc<Hosts>) -> u32 {
    let pin = hosts.define_host(&spec(CHILD, "there"), T0).unwrap();
    pin.attach(T0).unwrap()
}

fn running() -> Fake {
    Fake {
        session: Some(ChildSession {
            replicates: true,
            replicating: Replicating { now: 0, started: 1 },
        }),
        bytes: 1000,
        refused: Refused::default(),
    }
}

fn cx(recorder: &Recorder, second: u64) -> Cx<'_> {
    Cx {
        sink: recorder,
        tick: Tick {
            now: (T0 as u64 + second) * 1_000_000,
            uptime: Duration::from_secs(100 + second),
            elapsed: Duration::from_secs(1),
            update_every: 1,
        },
    }
}

type Threads = Vec<(u64, &'static str, u64, u64)>;

/// A process with the named threads, each with these microseconds of user and system time.
#[derive(Clone, Default)]
struct Made(Arc<Mutex<Threads>>);

impl Source for Made {
    fn memory(&self) -> ProcessMemory {
        ProcessMemory {
            resident: Some(1000 * 1024),
            anonymous: Some(600 * 1024),
            file: Some(400 * 1024),
            shared: Some(0),
            swap: Some(0),
            threads: Some(3),
        }
    }
    fn open_files(&self) -> Option<u64> {
        Some(1)
    }
    fn threads(&self, visit: &mut dyn FnMut(Thread<'_>)) {
        for (id, name, user, system) in self.0.lock().unwrap().iter() {
            visit(Thread {
                id: *id,
                name,
                user: *user,
                system: *system,
            });
        }
    }
}

fn figures() -> Figures {
    Figures {
        health_queries: 5,
        queried: vec![(
            QuerySource::Replication,
            Queried {
                queries: 2,
                points_read: 30,
                points_generated: 10,
            },
        )],
        statsd_bytes: Some((10, 0)),
        cloud: Some(Cloud::default()),
        memory: Memory {
            rrd: Some(1000),
            ..Memory::default()
        },
        memory_available: Some(1 << 30),
        dbengine: Some(Dbengine {
            ..Dbengine::default()
        }),
        sqlite: Some(nd_sqlite::CountersSnapshot {
            queries: 3,
            ok: 2,
            failed: 1,
            rows: 4,
            ..Default::default()
        }),
        registry: Some(nd_registry::Statistics::default()),
        ml: Some(Ml {
            counters: Arc::default(),
            bytes: 7,
        }),
        runtimes: vec![Runtime {
            name: "main",
            workers: 4,
            alive_tasks: 10,
            queued_tasks: 1,
            busy_us: 2_000_000,
        }],
        queues: vec![Queue {
            name: "ml",
            depth: Some(3),
            dropped: None,
        }],
        failures: Failures {
            panics: 1,
            restarts: 2,
        },
    }
}

struct Daemon {
    pulse: Pulse,
    recorder: Arc<Recorder>,
    process: Made,
    hosts: Arc<Hosts>,
    child: Arc<Host>,
}

fn daemon(extended: bool) -> Daemon {
    let (hosts, _, child) = hosts();
    let process = Made::default();
    *process.0.lock().unwrap() = vec![(1, "netdata", 100, 50), (2, "P[proc]", 10, 0)];
    Daemon {
        pulse: Pulse::of(
            Box::new(process.clone()),
            hosts.clone(),
            extended,
            Arc::default(),
        ),
        recorder: Recorder::new(),
        process,
        hosts,
        child,
    }
}

impl Daemon {
    fn collect(&mut self, second: u64, figures: &Figures, streaming: Option<&dyn Streaming>) {
        self.pulse
            .collect(&cx(&self.recorder, second), figures, streaming);
    }
    fn chart(&self, id: &str) -> Recorded {
        self.recorder
            .chart(id)
            .unwrap_or_else(|| panic!("no chart {id}"))
    }
    fn value(&self, id: &str, dimension: &str) -> i64 {
        self.chart(id).value(dimension).unwrap()
    }
}

fn kind(chart: &Recorded) -> &'static str {
    match chart.kind {
        ChartType::Line => "line",
        ChartType::Area => "area",
        ChartType::Stacked => "stacked",
        _ => "other",
    }
}

#[test]
fn charts_are_those_of_c() {
    let mut daemon = daemon(true);
    attach(&daemon.hosts);
    let counters = daemon.pulse.counters().clone();
    counters.web_bytes(10, 10);
    counters.request_completed(Duration::from_millis(2), 100, 40);
    counters.queries(QuerySource::Data, 1, 10, 5);
    daemon.collect(0, &figures(), Some(&running()));

    let tables = table::Tables::new();
    let sample = storage::Retention { space: 1, time: 2 };
    let retention = tables.stats(&storage::RETENTION);
    for tier in ["0", "1", "2"] {
        let instance = Instance::new(tier).label("tier", tier);
        retention.charts(instance).update(
            &Cx {
                tick: Tick {
                    update_every: 1,
                    ..cx(&daemon.recorder, 0).tick
                },
                sink: &*daemon.recorder,
            },
            &sample,
        );
    }

    let mine: HashMap<String, Recorded> = daemon
        .recorder
        .charts()
        .into_iter()
        .map(|(id, chart)| (id.replace(CHILD, "GUID"), chart))
        .collect();
    let mut compared = 0;
    for line in C_CHARTS.lines() {
        let c: Vec<&str> = line.split('\t').collect();
        let [
            id,
            context,
            family,
            title,
            units,
            priority,
            chart_type,
            plugin,
            module,
            every,
            dims,
            labels,
        ] = c[..]
        else {
            panic!("bad line {line}");
        };
        let chart = mine.get(id).unwrap_or_else(|| panic!("no chart {id}"));
        let described = (
            chart.context.as_str(),
            chart.family.as_str(),
            chart.title.as_str(),
            chart.units.as_str(),
            chart.priority.to_string(),
            kind(chart),
            chart.plugin.as_str(),
            chart.module.as_str(),
            chart.update_every.to_string(),
        );
        let expected = (
            context,
            family,
            title,
            units,
            priority.to_owned(),
            chart_type,
            plugin,
            module,
            every.to_owned(),
        );
        assert_eq!(described, expected, "{id}");
        let ids: Vec<&str> = chart.dimensions.iter().map(|d| d.id.as_str()).collect();
        match id {
            // C splits memory by its allocators
            "netdata.memory" => assert!(ids.contains(&"dbengine") && ids.contains(&"other")),
            // the recorder has only the tier of localhost
            "netdata.db_samples_collected" => assert_eq!(ids, ["tier0"]),
            _ => assert_eq!(ids.join(";"), dims, "{id}"),
        }
        for label in labels.split(';').filter(|l| !l.is_empty()) {
            let (name, value) = label.split_once('=').unwrap();
            assert_eq!(chart.label(name), Some(value), "{id}");
        }
        compared += 1;
    }
    assert_eq!(compared, C_CHARTS.lines().count());
}

#[test]
fn only_extended_charts_are_left_out_without_it() {
    let mut daemon = daemon(false);
    daemon.collect(0, &figures(), Some(&running()));
    let live = daemon.recorder.live();
    for id in [
        "netdata.compression_ratio",
        "netdata.sqlite3_queries",
        "netdata.heartbeat",
        "netdata.ml_memory_used",
        "netdata.dbengine_memory",
        "netdata.network_aclk_messages",
        "netdata.streaming_rejections_inbound",
    ] {
        assert!(!live.iter().any(|l| l == id), "{id}");
    }
    for id in [
        "netdata.server_cpu",
        "netdata.dbengine_global_errors",
        "netdata.aclk_mqtt_inflight",
        "netdata.aclk_puback_latency_stats",
        "netdata.netdata.streaming_inbound_permanent",
        "netdata.thread_cpu_main",
        "netdata.task_failures",
    ] {
        assert!(live.iter().any(|l| l == id), "{id} in {live:?}");
    }
}

#[test]
fn waits_for_a_slow_disk_are_shown() {
    let mut daemon = daemon(false);
    let mut figures = figures();
    let tier = nd_dbengine::engine::IoStatistics {
        collection_waits: 3,
        ..Default::default()
    };
    if let Some(dbengine) = &mut figures.dbengine {
        dbengine.engine.tiers = vec![tier, tier];
    }
    daemon.collect(0, &figures, None);
    assert_eq!(
        daemon.value("netdata.dbengine_collection_waits", "waited"),
        6
    );
}

#[test]
fn web_figures_stay_between_requests() {
    let mut daemon = daemon(true);
    let counters = daemon.pulse.counters().clone();
    daemon.collect(0, &figures(), None);
    assert_eq!(daemon.value("netdata.response_time", "average"), 0);
    // nothing was compressed yet
    assert_eq!(daemon.recorder.chart("netdata.compression_ratio"), None);

    counters.client_connected();
    counters.client_connected();
    counters.client_disconnected();
    counters.request_completed(Duration::from_micros(1000), 100, 25);
    counters.request_completed(Duration::from_micros(3000), 100, 25);
    daemon.collect(1, &figures(), None);
    assert_eq!(daemon.value("netdata.clients", "clients"), 1);
    assert_eq!(daemon.value("netdata.requests", "requests"), 2);
    assert_eq!(daemon.value("netdata.response_time", "average"), 2000);
    assert_eq!(daemon.value("netdata.response_time", "max"), 3000);
    assert_eq!(daemon.value("netdata.compression_ratio", "savings"), 75_000);

    daemon.collect(2, &figures(), None);
    assert_eq!(daemon.value("netdata.response_time", "average"), 2000);
    assert_eq!(daemon.value("netdata.response_time", "max"), 2000);
}

#[test]
fn queries_and_network() {
    let mut daemon = daemon(false);
    let counters = daemon.pulse.counters().clone();
    daemon.collect(0, &Figures::default(), None);
    assert_eq!(daemon.recorder.chart("netdata.db_points_results"), None);
    assert_eq!(daemon.recorder.chart("netdata.network_api"), None);
    assert_eq!(daemon.recorder.chart("netdata.aclk_mqtt_inflight"), None);

    counters.queries(QuerySource::Data, 2, 100, 20);
    counters.queries(QuerySource::Health, 1, 0, 0);
    counters.web_bytes(3, 4);
    daemon.collect(1, &figures(), None);
    assert_eq!(daemon.value("netdata.queries", "/api/vX/data"), 2);
    assert_eq!(daemon.value("netdata.queries", "health"), 6);
    assert_eq!(daemon.value("netdata.queries", "replication"), 2);
    assert_eq!(daemon.value("netdata.db_samples_read", "replication"), 30);
    assert_eq!(daemon.value("netdata.db_points_results", "replication"), 10);
    assert_eq!(daemon.value("netdata.db_samples_read", "/api/vX/data"), 100);
    assert_eq!(
        daemon.value("netdata.db_points_results", "/api/vX/data"),
        20
    );
    let api = daemon.chart("netdata.network_api");
    assert_eq!((api.value("in"), api.value("out")), (Some(3), Some(4)));
    assert_eq!(daemon.value("netdata.network_statsd", "in"), 10);
}

#[test]
fn processor_by_kind_of_thread() {
    let mut daemon = daemon(false);
    daemon.collect(0, &Figures::default(), None);
    assert_eq!(daemon.value("netdata.thread_cpu_collectors", "user"), 10);
    assert_eq!(daemon.value("netdata.thread_cpu_main", "system"), 50);
    let label = daemon.chart("netdata.thread_cpu_main");
    assert_eq!(label.label("subsystem"), Some("main"));
    assert_eq!(
        label.dimension("user").unwrap().algorithm,
        Algorithm::Incremental
    );

    // the collector ended, and another thread of its kind started with its number
    *daemon.process.0.lock().unwrap() = vec![(1, "netdata", 101, 50), (2, "P[tc]", 3, 0)];
    daemon.collect(1, &Figures::default(), None);
    assert_eq!(daemon.value("netdata.thread_cpu_collectors", "user"), 13);
    assert_eq!(daemon.value("netdata.thread_cpu_main", "user"), 101);

    // the system does not answer once: nothing is lost, and nothing counts twice
    let threads = std::mem::take(&mut *daemon.process.0.lock().unwrap());
    daemon.collect(2, &Figures::default(), None);
    *daemon.process.0.lock().unwrap() = threads;
    daemon.collect(3, &Figures::default(), None);
    assert_eq!(daemon.value("netdata.thread_cpu_main", "user"), 101);
}

#[test]
fn names_of_threads() {
    let expected = [
        ("DBENGINE", "storage"),
        ("METASYNC", "metadata"),
        ("TRAIN[0]", "ml"),
        ("STREAM[1]", "streaming"),
        ("P[proc netdev]", "collectors"),
        ("WORKER", "runtime"),
        ("tokio-rt-worker", "runtime"),
        ("netdata", "main"),
        ("strange", "other"),
        ("WEB[3]", "web"),
        ("WEBLIGHT[0]", "web"),
        ("ACLKQRY", "cloud"),
        ("ACLKSYNC", "cloud"),
        ("STATSD_FLUSH", "collectors"),
        ("LOG[files]", "logging"),
    ];
    for (name, subsystem) in expected {
        assert_eq!(subsystem_of(name), subsystem, "{name}");
    }
    assert!(SUBSYSTEMS.contains(&"other"));
}

/// The names that the sources of the daemon give to threads: the literals next to the calls that make threads, up to
/// their closures. Names start with two capitals, which parts and options do not. A name that only a variable holds
/// at the call is not found.
#[cfg(unix)]
fn names_in_sources() -> Vec<String> {
    const CALLS: [&str; 6] = [
        "thread_name(",
        "thread::Builder::new()",
        "parts.thread(",
        "parts.ticking(",
        "Workers::new(",
        "Pool::new(",
    ];
    fn sources(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_dir() && name != "tests" && name != "target" {
                sources(&path, found);
            } else if name != "tests.rs" && path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                // the tests of a file come last
                let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap_or("");
                let is_name = |l: &&str| {
                    l.starts_with("P[")
                        || l.chars().take_while(char::is_ascii_uppercase).count() > 1
                };
                for call in CALLS {
                    for after in code.split(call).skip(1) {
                        let window = after.split(['|', ';']).next().unwrap_or("");
                        let literals = window.split('"').skip(1).step_by(2);
                        let names = literals.map(|l| l.strip_prefix('&').unwrap_or(l));
                        found.extend(names.filter(is_name).map(str::to_owned));
                    }
                }
                // the member of a collector's description
                for after in code.split("thread: \"").skip(1) {
                    let name = after.split('"').next();
                    found.extend(name.filter(is_name).map(str::to_owned));
                }
            }
        }
    }
    let mut found = Vec::new();
    sources(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".."),
        &mut found,
    );
    found.sort();
    found.dedup();
    found
}

// it reads the sources, which the machine of Windows does not have
#[cfg(unix)]
#[test]
fn every_thread_of_the_daemon_has_a_subsystem() {
    let names = names_in_sources();
    // the search still sees the calls
    for known in ["ACLKQRY", "DBENGINE", "METASYNC", "STATSD_FLUSH", "WEB"] {
        assert!(names.iter().any(|n| n == known), "{known} in {names:?}");
    }
    let unknown: Vec<&String> = names
        .iter()
        .filter(|n| subsystem_of(n) == "other")
        .collect();
    assert!(
        unknown.is_empty(),
        "threads without a subsystem: {unknown:?}"
    );
}

#[test]
fn memory_and_process() {
    let mut daemon = daemon(false);
    let mut figures = figures();
    figures.dbengine.as_mut().unwrap().engine.hot_bytes = 24_000;
    daemon.collect(0, &figures, None);
    let memory = daemon.chart("netdata.memory");
    assert_eq!(memory.value("dbengine"), Some(24_000));
    assert_eq!(memory.value("other"), Some(1000 * 1024 - 25_000));
    assert_eq!(memory.value("sqlite3"), None);
    assert_eq!(
        daemon.value("netdata.process_memory", "anonymous"),
        600 * 1024
    );
    assert_eq!(daemon.value("netdata.process_threads", "threads"), 3);
    assert_eq!(daemon.value("netdata.process_file_descriptors", "open"), 1);
    assert_eq!(daemon.value("netdata.queue_depth_ml", "items"), 3);
    assert_eq!(daemon.recorder.chart("netdata.queue_drops_ml"), None);
    let busy = daemon.chart("netdata.runtime_busy_main");
    assert_eq!(busy.dimension("busy").unwrap().divisor, 40_000);
    assert_eq!(busy.label("runtime"), Some("main"));
}

#[test]
fn states_of_nodes() {
    let mut daemon = daemon(true);
    let permanent = "netdata.netdata.streaming_inbound_permanent";
    let state = format!("netdata.streaming.in.state.{CHILD}");
    let age = format!("netdata.streaming.in.age.{CHILD}");
    let connection = attach(&daemon.hosts);
    let session = |now, started| Fake {
        session: Some(ChildSession {
            replicates: true,
            replicating: Replicating { now, started },
        }),
        bytes: 1000,
        refused: Refused::default(),
    };

    daemon.collect(0, &Figures::default(), Some(&session(0, 0)));
    assert_eq!(daemon.value(permanent, "local"), 1);
    // the contexts of the archived host are not loaded yet
    assert_eq!(daemon.value(permanent, "loading"), 1);
    assert_eq!(daemon.value(permanent, "waiting replication"), 1);
    assert_eq!(daemon.value(&state, "waiting replication"), 1);

    daemon.collect(1, &Figures::default(), Some(&session(2, 2)));
    assert_eq!(daemon.value(permanent, "replicating"), 1);

    daemon.collect(2, &Figures::default(), Some(&session(0, 2)));
    // charts that replicate later do not take it back
    daemon.collect(5, &Figures::default(), Some(&session(1, 3)));
    assert_eq!(daemon.value(permanent, "running"), 1);
    assert_eq!(daemon.value(&state, "running"), 1);
    assert_eq!(daemon.value(&age, "age"), 3);
    assert_eq!(daemon.value("netdata.streaming_outbound", "running"), 1);

    daemon.child.detach(connection, T0 + 6);
    let gone = Fake {
        session: None,
        bytes: 1500,
        refused: Refused::default(),
    };
    daemon.collect(6, &Figures::default(), Some(&gone));
    assert_eq!(daemon.value(permanent, "stale disconnected"), 1);
    assert_eq!(daemon.value(&state, "offline"), 1);
    assert_eq!(daemon.value(&age, "age"), 0);
    // received from the child, and sent to it and to the parent
    let traffic = daemon.chart("netdata.network_streaming");
    assert_eq!(traffic.value("in"), Some(1500));
    assert_eq!(traffic.value("out"), Some(650));
}

#[test]
fn refused_samples_of_a_child_are_charted() {
    let mut daemon = daemon(false);
    let id = format!("netdata.streaming.in.refused.{CHILD}");
    attach(&daemon.hosts);
    daemon.collect(0, &Figures::default(), Some(&running()));
    assert!(daemon.recorder.chart(&id).is_none());

    let mut child = running();
    child.refused.invalid_time = 3;
    child.refused.dimension_gone = 1;
    daemon.collect(1, &Figures::default(), Some(&child));
    let chart = daemon.chart(&id);
    assert_eq!(chart.context, "netdata.streaming.in.refused");
    assert_eq!(chart.label("hostname"), Some("there"));
    assert_eq!(chart.value("invalid time"), Some(3));
    assert_eq!(chart.value("dimension gone"), Some(1));
    assert_eq!(chart.value("clock back"), Some(0));
}

#[test]
fn a_child_that_is_removed_loses_its_charts() {
    let mut daemon = daemon(false);
    let traffic = format!("netdata.streaming.in.traffic.{CHILD}");
    daemon.collect(0, &Figures::default(), Some(&running()));
    let chart = daemon.chart(&traffic);
    assert_eq!(chart.label("machine_guid"), Some(CHILD));
    assert_eq!(chart.label("hostname"), Some("there"));
    assert_eq!(chart.context, "netdata.streaming.in.traffic");
    daemon.hosts.remove_host(&daemon.child).unwrap();
    daemon.collect(1, &Figures::default(), Some(&running()));
    assert!(daemon.chart(&traffic).obsolete);
}

#[test]
fn events_by_reason() {
    let mut daemon = daemon(true);
    attach(&daemon.hosts);
    daemon.collect(0, &Figures::default(), Some(&running()));
    let reason = |code: i32| HandshakeReason(code).name().to_ascii_lowercase();
    let rejected = "netdata.streaming_rejections_inbound";
    let left = "netdata.streaming_disconnects_inbound";
    assert_eq!(daemon.value(rejected, "connect"), 7);
    assert_eq!(daemon.value(rejected, &reason(-4)), 2);
    assert_eq!(daemon.value(left, &reason(-13)), 3);
    assert_eq!(daemon.value(left, "connected"), 1);
    let parents = "netdata.streaming_rejections_outbound";
    assert_eq!(daemon.value(parents, "other"), 1);
    assert_eq!(daemon.value(parents, "connect"), 2);
}

#[test]
fn retention_is_a_share_of_the_limits() {
    let tier = nd_storage::TierStatistics {
        disk_used: 25,
        disk_free: 75,
        first_time: Some(900),
        max_retention: Some(50),
        ..Default::default()
    };
    let kept = storage::Retention::of(&tier, 1000);
    assert_eq!((kept.space, kept.time), (25, 100));
    let limited = storage::Retention::of(
        &nd_storage::TierStatistics {
            disk_max: 50,
            max_retention: None,
            ..tier
        },
        1000,
    );
    assert_eq!((limited.space, limited.time), (50, 0));
}

#[test]
fn exporting_charts() {
    let recorder = Recorder::new();
    let mut charts = ExportingCharts::default();
    let mut report = nd_exporting::Report {
        instance: "graphite:main".to_owned(),
        update_every: 10,
        stats: nd_exporting::Stats {
            buffered_metrics: 4,
            buffered_bytes: 100,
            sent_bytes: 90,
            ..Default::default()
        },
        cpu: nd_exporting::CpuTime {
            user: 2000,
            system: 1000,
        },
    };
    charts.update(&*recorder, &report);
    report.stats.buffered_bytes = 200;
    charts.update(&*recorder, &report);
    let mut all = recorder.charts();
    let cpu = all.shift_remove("netdata.exporting_graphite:main_thread_cpu");
    let cpu = cpu.unwrap();
    assert_eq!(cpu.context, "netdata.exporting_instance");
    assert_eq!(cpu.value("user"), Some(2000));
    assert_eq!(all.len(), nd_exporting::CHARTS.len());
    for (def, chart) in nd_exporting::CHARTS.iter().zip(all.values()) {
        assert_eq!(chart.context, def.context);
        assert_eq!(chart.plugin, "exporting");
        assert_eq!(chart.update_every, 10);
    }
    let size = all
        .values()
        .find(|c| c.context == "netdata.exporting_data_size")
        .unwrap();
    assert_eq!(size.value("buffered"), Some(200));
    assert_eq!(size.value("sent"), Some(90));

    charts.update_main(&*recorder, report.cpu, 1);
    let all = recorder.charts();
    let main = all.get("netdata.exporting_main_thread_cpu").unwrap();
    assert_eq!(main.context, "netdata.exporting_cpu_usage");
    assert_eq!((main.update_every, main.value("system")), (1, Some(1000)));
}

#[test]
fn machine_learning_charts_of_a_host() {
    let (hosts, local, child) = hosts();
    attach(&hosts);
    let mut charts = MlCharts::default();
    let detection = nd_ml::Detection {
        running: true,
        counts: Default::default(),
        anomaly_rate: 250,
        contexts: vec![("system.cpu".to_owned(), 100)],
        events: Some((false, false)),
    };
    charts.host(&child, &local, &detection, 1, false);
    let rate = format!("anomaly_detection.anomaly_rate_on_{LOCAL}");
    let chart = child.chart_by_id(&rate).expect("the chart of the host");
    assert!(
        chart
            .flags()
            .contains(nd_model::ChartFlags::ANOMALY_DETECTION)
    );
    let by_context = format!("anomaly_detection.context_anomaly_rate_on_{LOCAL}");
    let by_context = child.chart_by_id(&by_context).unwrap();
    assert!(by_context.dimension("system.cpu").is_some());
    assert!(local.charts().is_empty());

    // removed hosts are given up, the others stay
    let gone = hosts.by_guid(&ARCHIVED.parse().unwrap()).unwrap();
    charts.host(&gone, &local, &detection, 1, false);
    let kept = Arc::downgrade(&gone);
    hosts.remove_host(&gone).unwrap();
    drop(gone);
    assert!(kept.upgrade().is_some());
    charts.forget_removed(&hosts);
    assert!(kept.upgrade().is_none(), "the charts keep a removed host");
    let held = Arc::strong_count(&child);
    charts.forget_removed(&hosts);
    assert_eq!(Arc::strong_count(&child), held);
}

#[test]
fn durations_between_two_looks() {
    let counters = Counters::default();
    for ms in [3, 1, 2] {
        counters.cloud_acknowledged(Duration::from_millis(ms));
    }
    let taken = counters.acks.take();
    assert_eq!((taken.min, taken.average, taken.max), (1000, 2000, 3000));
    assert_eq!(counters.acks.take(), Default::default());
    assert_eq!(counters.clients.load(Relaxed), 0);
}

#[test]
fn a_runtime_tells_its_figures() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .build()
        .unwrap();
    let figures = Runtime::of("test", runtime.handle());
    assert_eq!((figures.name, figures.workers), ("test", 2));
}
