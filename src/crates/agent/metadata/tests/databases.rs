// SPDX-License-Identifier: GPL-3.0-or-later
//! The tests of `nd-metadata`. `fixtures/c-parent` holds databases that the C daemon (v2.13.0-2773-g5e09cda807)
//! made as a parent with one child, both with a plugin of two invented charts. System details and labels that
//! described the machine were then replaced or removed with `sqlite3`; names and GUIDs are invented. The C daemon
//! wrote no contexts, as it does that only when it talks to Cloud.

use nd_base::{Algorithm, ChartType, DbMode};
use nd_metadata::{
    AgentEvent, ArchivedHost, Chart, ChartSummary, Context, Dimension, DimensionData,
    DimensionRetention, DimensionSummary, Error, Host, Label, Limits, LoadPolicy, Loaded,
    Maintenance, Reader, RejectReason, Store, Write, Writer, WriterOptions,
};
use nd_sqlite::{Config, Database, Location, Settings, open_context, open_meta};
use std::{
    collections::HashSet,
    fs,
    ops::ControlFlow,
    path::Path,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use uuid::Uuid;

const PARENT: Uuid = Uuid::from_u128(0x11111111_1111_4111_8111_111111111111);
const CHILD: Uuid = Uuid::from_u128(0x22222222_2222_4222_8222_222222222222);
const ANY_TIME: LoadPolicy = LoadPolicy {
    now: 1_800_000_000,
    cleanup_ephemeral_after: 0,
};

/// The engine of the tests: these dimensions have no data.
#[derive(Default)]
struct Engine {
    gone: Mutex<HashSet<Uuid>>,
    none_at_all: bool,
}

impl DimensionData for Engine {
    fn retention(&self, dimension: Uuid) -> DimensionRetention {
        if self.none_at_all {
            DimensionRetention::NoEngine
        } else if self.gone.lock().unwrap().contains(&dimension) {
            DimensionRetention::Gone
        } else {
            DimensionRetention::Stored
        }
    }
}

struct Daemon {
    store: Arc<Store>,
    meta: Arc<Database>,
    context: Arc<Database>,
    _dir: TempDir,
}

fn open(dir: TempDir) -> Daemon {
    let config = Config::new(Location::Directory(dir.path().into()), Settings::default());
    let meta = Arc::new(open_meta(&config).unwrap());
    let context = Arc::new(open_context(&config).unwrap());
    Daemon {
        store: Arc::new(Store::new(Arc::clone(&meta), Arc::clone(&context))),
        meta,
        context,
        _dir: dir,
    }
}

fn empty() -> Daemon {
    open(TempDir::new().unwrap())
}

fn from_c() -> Daemon {
    let dir = TempDir::new().unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c-parent");
    for file in ["netdata-meta.db", "context-meta.db"] {
        fs::copy(fixtures.join(file), dir.path().join(file)).unwrap();
    }
    open(dir)
}

impl Daemon {
    fn apply(&self, batch: &[Write]) {
        self.store.apply(batch, &Engine::default()).unwrap();
    }

    fn reader(&self) -> Reader {
        self.store.reader().unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        let db = self.meta.lock().unwrap();
        db.query_first(sql, [], |row| row.get(0).unwrap())
            .unwrap()
            .unwrap()
    }

    fn hosts(&self, policy: LoadPolicy) -> (Vec<ArchivedHost>, Loaded) {
        let mut hosts = Vec::new();
        let loaded = self
            .reader()
            .for_each_archived_host(policy, |host| {
                hosts.push(host);
                ControlFlow::Continue(())
            })
            .unwrap();
        (hosts, loaded)
    }

    fn charts(&self, host: Uuid) -> Vec<ChartSummary> {
        let mut charts = Vec::new();
        self.reader()
            .for_each_chart(host, |chart| {
                charts.push(chart);
                ControlFlow::Continue(())
            })
            .unwrap();
        charts
    }

    fn dimensions(&self, host: Uuid) -> Vec<DimensionSummary> {
        let mut dimensions = Vec::new();
        self.reader()
            .for_each_dimension(host, |dimension| {
                dimensions.push(dimension);
                ControlFlow::Continue(())
            })
            .unwrap();
        dimensions
    }

    fn contexts(&self, host: Uuid) -> Vec<Context> {
        let mut contexts = Vec::new();
        self.reader()
            .for_each_context(host, |context| {
                contexts.push(context);
                ControlFlow::Continue(())
            })
            .unwrap();
        contexts
    }
}

fn host(id: Uuid, hops: i32) -> Host {
    Host {
        id,
        hostname: format!("host-{hops}"),
        registry_hostname: "registry".into(),
        update_every: 2,
        os: "linux".into(),
        timezone: "Etc/UTC".into(),
        hops,
        memory_mode: DbMode::DbEngine,
        abbrev_timezone: "UTC".into(),
        utc_offset: 3600,
        program_name: "netdata".into(),
        program_version: "v2".into(),
        history_entries: 3600,
        health_enabled: true,
        last_connected: 1_700_000_000,
    }
}

fn chart(id: u128, host: Uuid) -> Chart {
    Chart {
        id: Uuid::from_u128(id),
        host,
        type_: "disk".into(),
        name_in_type: format!("c{id}"),
        name: Some(String::new()),
        family: "family".into(),
        context: "disk.io".into(),
        title: "Title".into(),
        units: "KiB/s".into(),
        plugin: "proc.plugin".into(),
        module: String::new(),
        priority: 200,
        update_every: 1,
        chart_type: ChartType::Area,
        memory_mode: DbMode::DbEngine,
        history_entries: 0,
    }
}

fn dimension(id: u128, chart: u128) -> Dimension {
    Dimension {
        id: Uuid::from_u128(id),
        chart: Uuid::from_u128(chart),
        dimension_id: format!("d{id}"),
        name: "reads".into(),
        multiplier: -1,
        divisor: 1024,
        algorithm: Algorithm::Incremental,
        hidden: false,
    }
}

fn label(name: &str, value: &str) -> Label {
    Label {
        name: name.into(),
        value: value.into(),
        source: 2,
    }
}

fn stored_host(id: Uuid, hops: i32) -> Write {
    Write::Host(Box::new(host(id, hops)))
}

fn stored_chart(id: u128, host: Uuid) -> Write {
    Write::Chart(Box::new(chart(id, host)))
}

fn stored_dimension(id: u128, chart: u128) -> Write {
    Write::Dimension(Box::new(dimension(id, chart)))
}

#[test]
fn what_the_c_daemon_stored_is_loaded() {
    let daemon = from_c();
    daemon.apply(&[Write::MachineGuidChanged(PARENT)]);

    let (hosts, loaded) = daemon.hosts(ANY_TIME);
    assert_eq!((loaded.hosts, loaded.skipped), (1, 0));
    let child = &hosts[0];
    assert_eq!(
        child.host,
        Host {
            id: CHILD,
            hostname: "fixture-child".into(),
            registry_hostname: "fixture-child".into(),
            update_every: 1,
            os: "linux".into(),
            timezone: "Etc/UTC".into(),
            hops: 1,
            memory_mode: DbMode::DbEngine,
            abbrev_timezone: "UTC".into(),
            utc_offset: 0,
            program_name: "netdata".into(),
            program_version: "v2.13.0-2773-g5e09cda807".into(),
            history_entries: 0,
            health_enabled: false,
            last_connected: 1_798_569_824,
        }
    );
    assert_eq!(child.system_info.len(), 27);
    assert!(
        child
            .system_info
            .contains(&("NETDATA_HOST_OS_NAME".into(), "Fixture Linux".into()))
    );
    assert!(child.labels.contains(&label("rack", "r1")));
    assert!(child.labels.contains(&Label {
        name: "_aclk_available".into(),
        value: "true".into(),
        source: 9
    }));
    assert_eq!((child.node_id, child.ephemeral), (None, false));

    let charts = daemon.charts(CHILD);
    assert_eq!(charts.len(), 2);
    let alpha = &charts[0];
    assert_eq!(alpha.chart_id, "fixture.alpha");
    assert_eq!(alpha.name.as_deref(), Some("alpha_name"));
    assert_eq!(
        (alpha.context.as_str(), alpha.units.as_str()),
        ("fixture.alpha", "items/s")
    );
    assert_eq!((alpha.priority, alpha.update_every), (1000, 1));
    assert_eq!(alpha.chart_type, ChartType::Area);
    assert_eq!(charts[1].name, None);
    assert_eq!(charts[1].chart_type, ChartType::Stacked);

    let dimensions = daemon.dimensions(CHILD);
    let ids: Vec<_> = dimensions.iter().map(|d| &*d.dimension_id).collect();
    assert_eq!(ids, ["in", "out", "secret", "used", "free"]);
    assert_eq!(dimensions[1].name, "sent");
    assert_eq!(dimensions[0].algorithm, Algorithm::Incremental);
    assert_eq!(dimensions[3].algorithm, Algorithm::PercentOfAbsoluteRow);
    assert!(dimensions[2].hidden && !dimensions[1].hidden);
    assert_eq!(dimensions[0].chart, alpha.id);
    assert_eq!(
        dimensions[0].id,
        Uuid::from_u128(0x4aa94dc2_e84e_422d_bba7_a3feff5cd870)
    );

    let reader = daemon.reader();
    let mut labels = reader.chart_labels(alpha.id).unwrap();
    labels.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<_> = labels.iter().map(|l| (&*l.name, l.source)).collect();
    assert_eq!(
        names,
        [
            ("_collect_module", 1),
            ("_collect_plugin", 1),
            ("color", 1),
            ("shape", 2)
        ]
    );
    let mut all = 0;
    reader
        .for_each_dimension_id(|_| {
            all += 1;
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(all, 10);
    assert_eq!(
        reader.agent_event_median(AgentEvent::StartTime).unwrap(),
        Some(3_819_618)
    );
    assert_eq!(
        reader.agent_event_median(AgentEvent::ShutdownTime).unwrap(),
        None
    );
    assert_eq!(reader.node_id(CHILD).unwrap(), None);
    assert_eq!(reader.host_ids(Some("fixture-child")).unwrap(), [CHILD]);
    assert_eq!(reader.host_ids(None).unwrap().len(), 2);
}

#[test]
fn hosts_charts_and_dimensions_come_back() {
    let daemon = empty();
    let mut info = vec![(
        "NETDATA_SYSTEM_ARCHITECTURE".to_string(),
        Some("x86_64".to_string()),
    )];
    info.push(("NETDATA_SYSTEM_CONTAINER".into(), None));
    let batch = [
        stored_host(CHILD, 1),
        Write::SystemInfo {
            host: CHILD,
            values: info,
        },
        Write::HostLabels {
            host: CHILD,
            labels: vec![label("a", "1"), label("b", "2")],
        },
        stored_chart(7, CHILD),
        stored_dimension(70, 7),
        Write::ChartLabels {
            chart: Uuid::from_u128(7),
            labels: vec![label("old", "x"), label("kept", "y")],
        },
    ];
    daemon.apply(&batch);
    // a batch can be repeated
    daemon.apply(&batch);

    let (hosts, _) = daemon.hosts(ANY_TIME);
    assert_eq!(hosts[0].host, host(CHILD, 1));
    assert_eq!(
        hosts[0].system_info[1],
        ("NETDATA_SYSTEM_CONTAINER".into(), "unknown".into())
    );
    assert_eq!(hosts[0].labels.len(), 2);
    assert_eq!(daemon.charts(CHILD)[0].name, None);
    assert_eq!(daemon.dimensions(CHILD).len(), 1);
    assert_eq!(daemon.count("SELECT count(*) FROM node_instance"), 1);
    assert_eq!(
        daemon.count("SELECT count(*) FROM dimension WHERE options IS NULL"),
        1
    );

    // labels that are not given are gone; marks of a running daemon are not stored
    let mut marked = label("kept", "z");
    marked.source |= 1 << 31;
    daemon.apply(&[
        Write::HostLabels {
            host: CHILD,
            labels: vec![],
        },
        Write::ChartLabels {
            chart: Uuid::from_u128(7),
            labels: vec![marked],
        },
    ]);
    assert!(daemon.hosts(ANY_TIME).0[0].labels.is_empty());
    let labels = daemon.reader().chart_labels(Uuid::from_u128(7)).unwrap();
    assert_eq!(
        labels,
        [Label {
            name: "kept".into(),
            value: "z".into(),
            source: 2
        }]
    );
}

#[test]
fn contexts_are_stored_and_deleted() {
    let daemon = empty();
    let context = Context {
        id: "disk.io".into(),
        version: 1_700_000_100,
        title: "Title".into(),
        chart_type: ChartType::Heatmap,
        units: "KiB/s".into(),
        family: None,
        priority: 200,
        first_time: 1_700_000_000,
        last_time: 1_700_000_100,
        deleted: false,
    };
    let store = Write::Context {
        host: CHILD,
        context: Box::new(context.clone()),
    };
    daemon.apply(std::slice::from_ref(&store));
    assert_eq!(daemon.contexts(CHILD), [context]);
    daemon.apply(&[Write::DeleteContext {
        host: CHILD,
        context: "disk.io".into(),
    }]);
    assert!(daemon.contexts(CHILD).is_empty());
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 1);
}

#[test]
fn node_and_claim_ids() {
    let daemon = empty();
    let (claim, node) = (Uuid::from_u128(1), Uuid::from_u128(2));
    daemon.apply(&[
        stored_host(PARENT, 0),
        stored_host(CHILD, 1),
        Write::ClaimId {
            host: PARENT,
            claim_id: Some(claim),
        },
        Write::NodeId {
            host: CHILD,
            node_id: Some(node),
        },
    ]);
    let reader = daemon.reader();
    assert_eq!(reader.claim_id(PARENT).unwrap(), Some(claim));
    assert_eq!(reader.node_id(CHILD).unwrap(), Some(node));
    let mut nodes = Vec::new();
    reader
        .for_each_node_id(|host, node| {
            nodes.push((host, node));
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(nodes, [(CHILD, node)]);

    let invalidate = |claim_id| Write::InvalidateNodeIds {
        host: PARENT,
        claim_id,
    };
    daemon.apply(&[invalidate(Some(claim))]);
    assert_eq!(daemon.reader().node_id(CHILD).unwrap(), Some(node));
    daemon.apply(&[invalidate(Some(Uuid::from_u128(3)))]);
    assert_eq!(daemon.reader().node_id(CHILD).unwrap(), None);
}

#[test]
fn ephemeral_hosts() {
    let daemon = empty();
    let ephemeral = Write::HostLabel {
        host: CHILD,
        label: label("_is_ephemeral", "true"),
    };
    let node = Write::NodeId {
        host: CHILD,
        node_id: Some(Uuid::from_u128(2)),
    };
    daemon.apply(&[stored_host(CHILD, 1), ephemeral, node]);
    let policy = LoadPolicy {
        now: 1_700_000_000 + 100,
        cleanup_ephemeral_after: 50,
    };
    // Cloud knows it
    assert_eq!(daemon.hosts(policy).1.hosts, 1);

    daemon.apply(&[Write::NodeId {
        host: CHILD,
        node_id: None,
    }]);
    assert_eq!(daemon.hosts(policy).1.skipped, 1);
    assert_eq!(daemon.hosts(ANY_TIME).1.hosts, 1);

    daemon.apply(&[Write::UnregisterNode(CHILD)]);
    assert_eq!(daemon.hosts(ANY_TIME).1.skipped, 1);
}

#[test]
fn a_changed_machine_guid_makes_the_old_host_a_child() {
    let daemon = empty();
    daemon.apply(&[stored_host(CHILD, 0), stored_host(PARENT, 0)]);
    daemon.apply(&[Write::MachineGuidChanged(PARENT)]);
    let (hosts, _) = daemon.hosts(ANY_TIME);
    assert_eq!(hosts.len(), 1);
    assert_eq!((hosts[0].host.id, hosts[0].host.hops), (CHILD, 1));
}

#[test]
fn agent_events() {
    let daemon = empty();
    let event = |value| Write::AgentEvent {
        kind: AgentEvent::ShutdownTime,
        version: "v2".into(),
        value,
    };
    daemon.apply(&[event(10), event(1000), event(30), event(20)]);
    let median = || {
        daemon
            .reader()
            .agent_event_median(AgentEvent::ShutdownTime)
            .unwrap()
    };
    assert_eq!(median(), Some(25));
    daemon
        .meta
        .lock()
        .unwrap()
        .execute_batch("UPDATE agent_event_log SET date_created = 1 WHERE value > 20")
        .unwrap();
    daemon.apply(&[Write::PruneAgentEvents]);
    assert_eq!(median(), Some(15));
}

#[test]
fn a_dimension_goes_only_without_data() {
    let daemon = empty();
    let id = Uuid::from_u128(70);
    daemon.apply(&[
        stored_chart(7, CHILD),
        stored_dimension(70, 7),
        Write::ChartLabels {
            chart: Uuid::from_u128(7),
            labels: vec![label("a", "1")],
        },
    ]);
    let delete = [Write::DeleteDimension(id)];
    daemon.apply(&delete);
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 1);

    let engine = Engine {
        none_at_all: true,
        ..Engine::default()
    };
    daemon.store.apply(&delete, &engine).unwrap();
    // with the last dimension go the chart and its labels
    for table in ["dimension", "chart", "chart_label"] {
        assert_eq!(daemon.count(&format!("SELECT count(*) FROM {table}")), 0);
    }
}

#[test]
fn a_failed_batch_stores_nothing_and_can_be_repeated() {
    let daemon = empty();
    let run = |sql: &str| {
        daemon.meta.lock().unwrap().execute_batch(sql).unwrap();
    };
    run("CREATE TRIGGER refuse BEFORE INSERT ON dimension BEGIN SELECT raise(ABORT, 'no'); END");
    let batch = [stored_chart(7, CHILD), stored_dimension(70, 7)];
    let failed = daemon.store.apply(&batch, &Engine::default());
    assert!(matches!(failed, Err(Error::Sqlite(_))));
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 0);
    run("DROP TRIGGER refuse");
    daemon.apply(&batch);
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 1);
}

fn limits() -> Limits {
    Limits {
        first_check_after: Duration::from_secs(10),
        context_first_after: Duration::from_secs(10),
        rows_per_step: 2,
        ..Limits::default()
    }
}

#[test]
fn clean_up() {
    let daemon = empty();
    let mut batch = vec![stored_host(CHILD, 1), stored_chart(1, CHILD)];
    batch.extend((10..15).map(|id| stored_dimension(id, 1)));
    // a chart without dimensions, labels without a chart, and alert rows of a host that is gone
    batch.push(stored_chart(2, CHILD));
    batch.push(Write::ChartLabels {
        chart: Uuid::from_u128(3),
        labels: vec![label("a", "1")],
    });
    daemon.apply(&batch);
    daemon
        .meta
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO health_log (health_log_id, host_id, alarm_id) VALUES (1, x'00', 1); \
             INSERT INTO health_log_detail (health_log_id) VALUES (1); \
             INSERT INTO alert_version (health_log_id) VALUES (1); \
             INSERT INTO alert_queue (host_id) VALUES (x'00')",
        )
        .unwrap();
    let engine = Engine::default();
    engine
        .gone
        .lock()
        .unwrap()
        .extend([10, 11, 13].map(Uuid::from_u128));

    let start = Instant::now();
    let mut maintenance = Maintenance::new(limits(), start);
    maintenance.run(&daemon.store, &engine, start).unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 5);

    // the dimensions first; the charts and labels in the passes in which the check before them rests
    let due = start + Duration::from_secs(11);
    maintenance.run(&daemon.store, &engine, due).unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 2);
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 2);
    for table in [
        "health_log",
        "health_log_detail",
        "alert_version",
        "alert_queue",
    ] {
        assert_eq!(daemon.count(&format!("SELECT count(*) FROM {table}")), 0);
    }
    maintenance.run(&daemon.store, &engine, due).unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 1);
    assert_eq!(daemon.count("SELECT count(*) FROM chart_label"), 1);
    maintenance.run(&daemon.store, &engine, due).unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM chart_label"), 0);
}

#[test]
fn queued_contexts_are_cleaned_up_host_by_host() {
    let daemon = empty();
    let mut other = chart(2, PARENT);
    other.context = "disk.ops".into();
    daemon.apply(&[
        stored_chart(1, CHILD),
        stored_dimension(10, 1),
        stored_dimension(11, 1),
        Write::Chart(Box::new(other)),
        stored_dimension(20, 2),
        Write::ScheduleContextCleanup {
            host: CHILD,
            context: "disk.io".into(),
        },
        Write::ScheduleContextCleanup {
            host: PARENT,
            context: "disk.io".into(),
        },
    ]);
    let engine = Engine::default();
    engine
        .gone
        .lock()
        .unwrap()
        .extend([10, 20].map(Uuid::from_u128));
    let start = Instant::now();
    // the check of all dimensions is not due
    let limits = Limits {
        first_check_after: Duration::from_secs(1000),
        ..limits()
    };
    let mut maintenance = Maintenance::new(limits, start);
    for _ in 0..3 {
        maintenance
            .run(&daemon.store, &engine, start + Duration::from_secs(10))
            .unwrap();
    }
    // 20 has no data, but its context was not queued for its host
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 2);
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 0);
}

fn writer(daemon: &Daemon, capacity: usize) -> Writer {
    let options = WriterOptions {
        capacity,
        data: Arc::new(Engine::default()),
        maintenance: Some(Maintenance::new(Limits::default(), Instant::now())),
    };
    Writer::start(Arc::clone(&daemon.store), options).unwrap()
}

#[test]
fn the_writer_stores_what_waits_and_refuses_what_does_not_fit() {
    let daemon = empty();
    let writer = writer(&daemon, 2);
    let (tell, told) = mpsc::channel();
    let submit = |batch: Vec<Write>| {
        let tell = tell.clone();
        writer.submit(batch, move |result| tell.send(result.is_ok()).unwrap())
    };

    // the writer of the database is taken: nothing is stored, and no caller waits
    let held = daemon.meta.lock().unwrap();
    submit(vec![stored_chart(1, CHILD)]).unwrap();
    while writer.waiting() != 0 {
        std::thread::yield_now();
    }
    submit(vec![stored_chart(2, CHILD), stored_chart(3, CHILD)]).unwrap();
    let rejected = submit(vec![stored_chart(4, CHILD)]).unwrap_err();
    assert_eq!(rejected.reason, RejectReason::Full);
    assert_eq!(rejected.batch, [stored_chart(4, CHILD)]);
    drop(held);

    let ended = writer.shutdown(Duration::from_secs(30));
    assert!(ended.finished && ended.dropped == 0);
    assert_eq!(told.try_iter().collect::<Vec<_>>(), [true, true]);
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 3);
    let rejected = submit(vec![]).unwrap_err();
    assert_eq!(rejected.reason, RejectReason::Closed);
}

#[test]
fn shutdown_gives_up_at_its_deadline() {
    let daemon = empty();
    let writer = writer(&daemon, 10);
    let (tell, told) = mpsc::channel();
    let held = daemon.meta.lock().unwrap();
    for id in [1, 2] {
        // the second batch is queued once the first is under way
        while writer.waiting() != 0 {
            std::thread::yield_now();
        }
        let tell = tell.clone();
        writer
            .submit(vec![stored_chart(id, CHILD)], move |result| {
                tell.send(result.map_err(|failed| (failed.batch.len(), failed.error.to_string())))
                    .unwrap()
            })
            .unwrap();
    }
    let ended = writer.shutdown(Duration::from_millis(50));
    assert!(!ended.finished);
    drop(held);
    // the batch that was under way is stored, the other one is given back
    assert_eq!(told.recv().unwrap(), Ok(()));
    assert_eq!(
        told.recv().unwrap(),
        Err((1, "the daemon is stopping".to_string()))
    );
    daemon.meta.close(Duration::from_secs(1));
    daemon.context.close(Duration::from_secs(1));
}
