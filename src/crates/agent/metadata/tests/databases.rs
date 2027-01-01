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
    io::{Seek as _, SeekFrom, Write as _},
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

/// The chart that has the identity now is where it is loaded from.
#[test]
fn a_dimension_that_another_chart_has_now_is_stored_under_that() {
    let daemon = from_c();
    daemon.apply(&[
        stored_host(PARENT, 0),
        stored_chart(1001, PARENT),
        stored_chart(1002, PARENT),
        stored_dimension(9001, 1001),
    ]);
    daemon.apply(&[stored_dimension(9001, 1002)]);
    let charts: Vec<_> = daemon
        .dimensions(PARENT)
        .iter()
        .filter(|d| d.id == Uuid::from_u128(9001))
        .map(|d| d.chart)
        .collect();
    assert_eq!(charts, [Uuid::from_u128(1002)]);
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
    maintenance
        .run(&daemon.store, &engine, start, &|| false)
        .unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 5);

    // the dimensions first; the charts and labels in the passes in which the check before them rests
    let due = start + Duration::from_secs(11);
    maintenance
        .run(&daemon.store, &engine, due, &|| false)
        .unwrap();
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
    maintenance
        .run(&daemon.store, &engine, due, &|| false)
        .unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 1);
    assert_eq!(daemon.count("SELECT count(*) FROM chart_label"), 1);
    maintenance
        .run(&daemon.store, &engine, due, &|| false)
        .unwrap();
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
            .run(
                &daemon.store,
                &engine,
                start + Duration::from_secs(10),
                &|| false,
            )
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

#[test]
fn without_an_engine_the_clean_up_of_contexts_removes_nothing() {
    let daemon = queued(1);
    let engine = Engine {
        none_at_all: true,
        ..Engine::default()
    };
    let start = Instant::now();
    let mut maintenance = Maintenance::new(limits(), start);
    let due = start + Duration::from_secs(10);
    maintenance
        .run(&daemon.store, &engine, due, &|| false)
        .unwrap();
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 1);
    // as in C, the context leaves the queue
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 0);
}

#[test]
fn a_dimension_without_its_chart_is_refused() {
    let daemon = empty();
    let chart = Uuid::from_u128(7);
    daemon.apply(&[stored_chart(7, CHILD), stored_dimension(70, 7)]);
    // the last dimension takes the chart with it
    let engine = Engine {
        none_at_all: true,
        ..Engine::default()
    };
    let delete = [Write::DeleteDimension(Uuid::from_u128(70))];
    daemon.store.apply(&delete, &engine).unwrap();

    let refused = daemon
        .store
        .apply(&[stored_host(CHILD, 1), stored_dimension(71, 7)], &engine);
    assert!(
        matches!(refused, Err(Error::MissingChart { chart: c, dimension })
            if c == chart && dimension == Uuid::from_u128(71)),
        "{refused:?}"
    );
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 0);
    assert_eq!(daemon.count("SELECT count(*) FROM host"), 0);

    // the chart after its dimension is too late
    let late = [stored_dimension(71, 7), stored_chart(7, CHILD)];
    assert!(daemon.store.apply(&late, &engine).is_err());
    daemon.apply(&[stored_chart(7, CHILD), stored_dimension(71, 7)]);
    // and an update of a stored dimension passes
    daemon.apply(&[stored_dimension(71, 7)]);
    assert_eq!(daemon.dimensions(CHILD).len(), 1);
}

/// An engine that takes its time, and says that nothing has data.
struct Slow {
    per_dimension: Duration,
    asked: mpsc::Sender<()>,
}

impl DimensionData for Slow {
    fn retention(&self, _: Uuid) -> DimensionRetention {
        let _ = self.asked.send(());
        std::thread::sleep(self.per_dimension);
        DimensionRetention::Gone
    }
}

/// A queued context of one host, with this many dimensions.
fn queued(dimensions: u128) -> Daemon {
    let daemon = empty();
    let mut batch = vec![stored_chart(1, CHILD)];
    batch.extend((0..dimensions).map(|id| stored_dimension(100 + id, 1)));
    batch.push(Write::ScheduleContextCleanup {
        host: CHILD,
        context: "disk.io".into(),
    });
    daemon.apply(&batch);
    daemon
}

#[test]
fn the_clean_up_of_contexts_keeps_to_its_slice_and_to_stop() {
    let daemon = queued(3);
    let (asked, _asks) = mpsc::channel();
    let engine = Slow {
        per_dimension: Duration::from_millis(250),
        asked,
    };
    let start = Instant::now();
    let limits = Limits {
        first_check_after: Duration::from_secs(1000),
        slice: Duration::from_millis(200),
        rows_per_step: 1,
        ..limits()
    };
    let mut maintenance = Maintenance::new(limits, start);
    let due = start + Duration::from_secs(10);
    let mut pass = |stop: bool| {
        maintenance
            .run(&daemon.store, &engine, due, &|| stop)
            .unwrap();
        daemon.count("SELECT count(*) FROM dimension")
    };

    assert_eq!(pass(true), 3);
    // one chunk fills the slice
    assert_eq!(pass(false), 2);
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 1);
    // queued while the walk is under way: it stays for the next round
    daemon.apply(&[Write::ScheduleContextCleanup {
        host: CHILD,
        context: "disk.ops".into(),
    }]);
    // the walk goes on where it stopped
    assert_eq!(pass(false), 1);
    assert_eq!(pass(false), 0);
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 1);
}

#[test]
fn a_shutdown_does_not_wait_for_the_clean_up() {
    let daemon = queued(100);
    let (asked, asks) = mpsc::channel();
    let limits = Limits {
        pass_every: Duration::from_millis(1),
        context_first_after: Duration::ZERO,
        first_check_after: Duration::from_secs(1000),
        rows_per_step: 1,
        ..Limits::default()
    };
    let options = WriterOptions {
        capacity: 10,
        data: Arc::new(Slow {
            per_dimension: Duration::from_millis(100),
            asked,
        }),
        maintenance: Some(Maintenance::new(limits, Instant::now())),
    };
    let writer = Writer::start(Arc::clone(&daemon.store), options).unwrap();
    asks.recv().unwrap();
    let (tell, told) = mpsc::channel();
    writer
        .submit(vec![stored_chart(2, CHILD)], move |result| {
            tell.send(result.is_ok()).unwrap()
        })
        .unwrap();
    // the pass would run for its whole slice of 5 seconds
    let ended = writer.shutdown(Duration::from_secs(3));
    assert!(ended.finished && ended.dropped == 0, "{ended:?}");
    assert_eq!(told.recv(), Ok(true));
}

struct Broken;

impl DimensionData for Broken {
    fn retention(&self, _: Uuid) -> DimensionRetention {
        panic!("broken engine")
    }
}

#[test]
fn a_panic_does_not_end_the_writer() {
    let daemon = empty();
    let options = WriterOptions {
        capacity: 10,
        data: Arc::new(Broken),
        maintenance: None,
    };
    let writer = Writer::start(Arc::clone(&daemon.store), options).unwrap();
    writer
        .submit(vec![], |_| panic!("broken callback"))
        .unwrap();
    let (tell, told) = mpsc::channel();
    let delete = vec![
        stored_chart(1, CHILD),
        Write::DeleteDimension(Uuid::from_u128(10)),
    ];
    for batch in [delete, vec![stored_chart(2, CHILD)]] {
        let tell = tell.clone();
        writer
            .submit(batch, move |result| {
                let failed = result.map_err(|f| (f.batch.len(), f.error.to_string()));
                tell.send(failed).unwrap()
            })
            .unwrap();
    }
    let patience = Duration::from_secs(30);
    assert_eq!(
        told.recv_timeout(patience).unwrap(),
        Err((2, "storing the batch panicked".to_string()))
    );
    assert_eq!(told.recv_timeout(patience).unwrap(), Ok(()));
    let ended = writer.shutdown(patience);
    assert!(ended.finished && ended.dropped == 0);
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 1);
}

#[test]
fn damage_that_a_reader_sees_requests_a_recovery() {
    let daemon = empty();
    daemon.apply(&[stored_chart(1, CHILD), stored_dimension(10, 1)]);
    // overwrites the first page of the dimension table and of each of its indexes
    let page_size = u64::try_from(daemon.count("PRAGMA page_size")).unwrap();
    let mut roots = Vec::new();
    {
        let db = daemon.meta.lock().unwrap();
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        db.query(
            "SELECT rootpage FROM sqlite_master WHERE tbl_name = 'dimension' AND rootpage > 0",
            [],
            |row| {
                roots.push(u64::try_from(row.get::<_, i64>(0).unwrap()).unwrap());
                ControlFlow::Continue(())
            },
        )
        .unwrap();
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(daemon._dir.path().join("netdata-meta.db"))
        .unwrap();
    let garbage = vec![0xAB; page_size as usize];
    for page in roots {
        file.seek(SeekFrom::Start((page - 1) * page_size)).unwrap();
        file.write_all(&garbage).unwrap();
    }

    let marker = daemon._dir.path().join(".netdata-meta.db.recover");
    assert!(!marker.exists());
    let read = daemon
        .reader()
        .for_each_dimension_id(|_| ControlFlow::Continue(()));
    assert!(matches!(read, Err(Error::Sqlite(_))), "{read:?}");
    assert!(marker.exists());
}

/// `dimensions` rows of new charts, each with ten of them.
fn new_charts(dimensions: u128) -> Vec<Write> {
    let of = |id: u128| {
        let chart = 1_000_000 + id / 10;
        let row = id.is_multiple_of(10).then(|| stored_chart(chart, CHILD));
        row.into_iter().chain([stored_dimension(id + 1, chart)])
    };
    (0..dimensions).flat_map(of).collect()
}

#[test]
fn a_large_batch_lets_others_have_the_database() {
    let daemon = empty();
    let writer = writer(&daemon, 1 << 20);
    // it has to take much longer than one turn, also on a fast machine: an M2 stores 100 000 of them in one
    const DIMENSIONS: u32 = 400_000;
    let batch = new_charts(DIMENSIONS.into());
    let changes = batch.len() as u64;
    writer.submit(batch, |_| ()).unwrap();
    while writer.made() == 0 {
        std::thread::yield_now();
    }
    // as health does for an event
    daemon
        .meta
        .lock()
        .unwrap()
        .execute_batch("INSERT INTO health_log (health_log_id) VALUES (1)")
        .unwrap();
    assert!(writer.made() < changes, "it waited for the whole batch");
    let ended = writer.shutdown(Duration::from_secs(60));
    assert!(ended.finished && ended.dropped == 0);
    let stored = daemon.count("SELECT count(*) FROM dimension");
    assert_eq!(stored, DIMENSIONS.into());
    assert_eq!(daemon.count("SELECT count(*) FROM health_log"), 1);
}

#[test]
fn the_rows_of_new_dimensions_overtake_what_describes_them() {
    let daemon = empty();
    let writer = writer(&daemon, 1000);
    let (tell, told) = mpsc::channel();
    let submit = |name: &'static str, batch: Vec<Write>| {
        let tell = tell.clone();
        writer
            .submit(batch, move |_| tell.send(name).unwrap())
            .unwrap();
    };
    let held = daemon.meta.lock().unwrap();
    submit("under way", vec![stored_chart(1, CHILD)]);
    while writer.waiting() != 0 {
        std::thread::yield_now();
    }
    let labels = Write::ChartLabels {
        chart: Uuid::from_u128(2),
        labels: vec![label("a", "1")],
    };
    submit("labels", vec![labels]);
    submit("rows", vec![stored_chart(2, CHILD), stored_dimension(3, 2)]);
    submit("deletion", vec![Write::DeleteDimension(Uuid::from_u128(4))]);
    assert_eq!((writer.waiting(), writer.waiting_first()), (4, 3));
    drop(held);
    let ended = writer.shutdown(Duration::from_secs(30));
    assert!(ended.finished && ended.dropped == 0);
    let order: Vec<_> = told.try_iter().collect();
    assert_eq!(order, ["under way", "rows", "deletion", "labels"]);
}

#[test]
fn a_node_that_cloud_forgot_does_not_get_its_id_back_from_the_queue() {
    let daemon = empty();
    daemon.apply(&[stored_host(CHILD, 1)]);
    let writer = writer(&daemon, 1000);
    let held = daemon.meta.lock().unwrap();
    writer.submit(vec![stored_chart(1, CHILD)], |_| ()).unwrap();
    while writer.waiting() != 0 {
        std::thread::yield_now();
    }
    let node_id = Write::NodeId {
        host: CHILD,
        node_id: Some(Uuid::from_u128(5)),
    };
    writer.submit(vec![node_id], |_| ()).unwrap();
    writer
        .submit(vec![Write::UnregisterNode(CHILD)], |_| ())
        .unwrap();
    drop(held);
    let ended = writer.shutdown(Duration::from_secs(30));
    assert!(ended.finished && ended.dropped == 0);
    assert_eq!(
        daemon.count("SELECT count(*) FROM node_instance WHERE node_id IS NOT NULL"),
        0
    );
}

#[test]
fn what_describes_a_host_goes_before_the_charts_that_wait() {
    let daemon = empty();
    let writer = writer(&daemon, 1000);
    let (tell, told) = mpsc::channel();
    let submit = |name: &'static str, batch: Vec<Write>| {
        let tell = tell.clone();
        writer
            .submit(batch, move |_| tell.send(name).unwrap())
            .unwrap();
    };
    let held = daemon.meta.lock().unwrap();
    submit("under way", vec![stored_chart(1, CHILD)]);
    while writer.waiting() != 0 {
        std::thread::yield_now();
    }
    submit("charts", vec![stored_chart(2, CHILD)]);
    submit("forgotten", vec![Write::UnregisterNode(CHILD)]);
    submit("more charts", vec![stored_chart(3, CHILD)]);
    let labels = Write::HostLabels {
        host: CHILD,
        labels: vec![label("a", "1")],
    };
    submit("host", vec![stored_host(CHILD, 1), labels]);
    drop(held);
    let ended = writer.shutdown(Duration::from_secs(30));
    assert!(ended.finished && ended.dropped == 0);
    let order: Vec<_> = told.try_iter().collect();
    // not before what changes the same rows
    assert_eq!(
        order,
        ["under way", "charts", "forgotten", "host", "more charts"]
    );
}

#[test]
fn no_commit_of_a_stop_copies_the_log() {
    let daemon = empty();
    let writer = writer(&daemon, 1000);
    let pages = || -> i64 {
        let db = daemon.meta.lock().unwrap();
        db.query_first("PRAGMA wal_autocheckpoint", [], |row| row.get(0).unwrap())
            .unwrap()
            .unwrap()
    };
    assert_ne!(pages(), 0);
    let held = daemon.meta.lock().unwrap();
    writer.submit(vec![stored_chart(1, CHILD)], |_| ()).unwrap();
    while writer.waiting() != 0 {
        std::thread::yield_now();
    }
    writer.submit(vec![stored_chart(2, CHILD)], |_| ()).unwrap();
    std::thread::scope(|scope| {
        let stop = scope.spawn(|| writer.shutdown(Duration::from_secs(30)));
        // the stop is known to the writer before it takes the next batch
        std::thread::sleep(Duration::from_millis(200));
        drop(held);
        assert!(stop.join().unwrap().finished);
    });
    assert_eq!(pages(), 0);
}

/// An engine whose answers take as long as a slow disk.
struct Unhurried(Duration);

impl DimensionData for Unhurried {
    fn retention(&self, _: Uuid) -> DimensionRetention {
        std::thread::sleep(self.0);
        DimensionRetention::Stored
    }
}

#[test]
fn a_shutdown_waits_while_changes_are_made() {
    let slow = |changes: u128| -> Vec<Write> {
        (0..changes)
            .map(|id| Write::DeleteDimension(Uuid::from_u128(id)))
            .collect()
    };
    let start = |daemon: &Daemon| {
        let options = WriterOptions {
            capacity: 1000,
            data: Arc::new(Unhurried(Duration::from_millis(20))),
            maintenance: None,
        };
        Writer::start(Arc::clone(&daemon.store), options).unwrap()
    };
    let daemon = empty();
    let writer = start(&daemon);
    writer.submit(slow(100), |_| ()).unwrap();
    // all of it takes two seconds, one change far less than the patience
    let ended = writer.shutdown_while_writing(Duration::from_secs(1), Duration::from_secs(60));
    assert!(ended.finished && ended.dropped == 0, "{ended:?}");

    // the limit counts all the same, and what was made until then stays
    let daemon = empty();
    let writer = start(&daemon);
    let mut batch = vec![stored_chart(1, CHILD), stored_dimension(2, 1)];
    batch.extend(slow(500));
    let (tell, told) = mpsc::channel();
    writer
        .submit(batch, move |result| tell.send(result.is_ok()).unwrap())
        .unwrap();
    let limit = Duration::from_millis(500);
    let ended = writer.shutdown_while_writing(Duration::from_secs(30), limit);
    assert!(!ended.finished || ended.dropped > 0, "{ended:?}");
    assert!(!told.recv().unwrap());
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 1);
}
