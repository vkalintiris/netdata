// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::SeqCst},
};

use nd_base::DbMode;
use nd_storage::{Retention, TierStatistics};
use nd_system_info::{SystemField, SystemInfo};
use parking_lot::Mutex;

use crate::{testing::*, *};

const NODE: &str = "33333333-3333-3333-3333-333333333333";

#[derive(Default)]
struct Daemon {
    data: Mutex<HostData>,
    lines: Mutex<Vec<String>>,
    /// The connection to end when a virtual node wants the host.
    child: Mutex<Option<u32>>,
    is_waiting: AtomicBool,
}
impl Daemon {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.lines.lock())
    }
    fn say(&self, line: impl Into<String>) {
        self.lines.lock().push(line.into());
    }
}
impl Hooks for Daemon {
    fn host_changed(&self, _: &Arc<Host>) {
        self.say("changed");
    }
    fn host_archiving(&self, host: &Arc<Host>) {
        self.is_waiting.store(true, SeqCst);
        assert!(host.pin().is_none(), "nobody can use a host that goes");
        self.say("archiving");
    }
    fn host_revived(&self, _: &Arc<Host>) {
        self.say("revived");
    }
    fn host_removed(&self, host: &Arc<Host>, replaced: bool) {
        assert!(host.charts().is_empty());
        self.say(format!("removed {replaced}"));
    }
    fn chart_removed(&self, _: &Arc<Chart>) {
        self.say("chart removed");
    }
    fn disconnect_child(&self, host: &Arc<Host>) {
        if let Some(id) = self.child.lock().take() {
            host.detach(id, 2000);
        }
    }
    fn host_data(&self, _: &Host) -> HostData {
        *self.data.lock()
    }
}

fn known_data() -> HostData {
    HostData {
        retention: Some(Retention {
            first: 500,
            last: 900,
        }),
        metrics: 10,
        instances: 5,
        contexts: 2,
        collected_metrics: 8,
        ..HostData::default()
    }
}

fn a_chart() -> ChartSpec<'static> {
    ChartSpec {
        type_id: "a",
        id: "b",
        ..ChartSpec::default()
    }
}

#[test]
fn hosts_get_defaults_and_updates() {
    let hooks = Arc::new(Daemon::default());
    let (hosts, local, engine) = daemon(hooks.clone());
    assert!(local.is_localhost && local.is_online());
    assert!(Arc::ptr_eq(
        &hosts.by_hostname("localhost").unwrap(),
        &local
    ));
    assert!(Arc::ptr_eq(&hosts.by_hostname("here").unwrap(), &local));
    hooks.take();

    let empty = HostSpec {
        os: "",
        timezone: "",
        abbreviated_timezone: "",
        program_name: "",
        program_version: "",
        update_every: 0,
        ..host_spec(CHILD, "", std::slice::from_ref(&engine))
    };
    let child = hosts.define_host(&empty, 1000).unwrap();
    let info = HostInfo::clone(&child.info());
    assert_eq!(
        [
            &*info.hostname,
            &info.registry_hostname,
            &info.os,
            &info.timezone
        ],
        ["localhost", "localhost", "unknown", "unknown"]
    );
    assert_eq!(
        [&*info.abbreviated_timezone, &info.program_name],
        ["UTC", "unknown"]
    );
    assert_eq!(info.update_every, 1);
    assert_eq!(hooks.take(), ["changed"]);

    let named = host_spec(CHILD, "child", std::slice::from_ref(&engine));
    let again = hosts.define_host(&named, 1000).unwrap();
    assert!(Arc::ptr_eq(&again, &child));
    assert_eq!(&*again.info().registry_hostname, "child");
    assert_eq!(hooks.take(), ["changed"]);
    drop(hosts.define_host(&named, 1000).unwrap());
    assert!(hooks.take().is_empty());

    let bad = hosts.define_host(&host_spec("hello", "", &[]), 1);
    assert_eq!(bad.err(), Some(HostError::InvalidMachineGuid));
    let node_id = uuid::Uuid::from_u128(5);
    child.node_id.store(Some(Arc::new(node_id)));
    assert!(Arc::ptr_eq(&hosts.by_node_id(&node_id).unwrap(), &child));
}

#[test]
fn one_child_at_a_time() {
    let (hosts, local, engine) = daemon(Arc::new(()));
    let spec = host_spec(CHILD, "child", &[engine]);
    let pin = hosts.define_host(&spec, 1000).unwrap();
    assert!(!pin.is_online());
    let id = pin.attach(1001).unwrap();
    assert!(pin.is_online());
    assert_eq!(pin.attach(1001), Err(HostError::Online));
    assert_eq!(local.pin().unwrap().attach(1), Err(HostError::Local));
    assert!(!pin.detach(id.wrapping_add(1), 1002), "another connection");

    let work = pin.connection.acquire(id).unwrap();
    std::thread::scope(|scope| {
        let end = scope.spawn(|| pin.detach(id, 1002));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!end.is_finished());
        assert_eq!(pin.attach(1002), Err(HostError::Busy));
        drop(work);
        assert!(end.join().unwrap());
    });
    assert!(!pin.is_online() && pin.last_disconnected() == 1002 && pin.last_connected() == 1001);
    assert!(pin.attach(1003).is_ok());
    assert_eq!(pin.last_disconnected(), 0);
}

#[test]
fn the_time_of_each_connection_is_to_be_stored() {
    let (hosts, _, engine) = daemon(Arc::new(()));
    let spec = host_spec(CHILD, "child", &[engine]);
    let to_store = HostFlags::METADATA_INFO | HostFlags::METADATA_UPDATE;
    for connected in [1000, 2000] {
        let pin = hosts.define_host(&spec, connected).unwrap();
        pin.clear_flags(to_store);
        let id = pin.attach(connected).unwrap();
        assert!(pin.flags().contains(to_store), "{connected}");
        assert_eq!(pin.last_connected(), connected);
        pin.detach(id, connected + 1);
    }
}

#[test]
fn a_child_that_left_is_archived_and_comes_back() {
    let hooks = Arc::new(Daemon::default());
    let (hosts, _, engine) = daemon(hooks.clone());
    *hooks.data.lock() = known_data();
    let spec = host_spec(CHILD, "child", std::slice::from_ref(&engine));
    let pin = hosts.define_host(&spec, 1000).unwrap();
    let id = pin.attach(1000).unwrap();
    let chart = pin.define_chart(&a_chart(), 1000).unwrap();
    pin.set_variable("$x", 5.0);
    pin.detach(id, 1000);
    hooks.take();

    let host = Arc::clone(&pin);
    hosts.clean_up(1100);
    assert!(!chart.flags().contains(ChartFlags::OBSOLETE));
    hosts.clean_up(1101);
    assert!(chart.flags().contains(ChartFlags::OBSOLETE));
    hooks.data.lock().receiving.now = 1;
    assert_eq!(hosts.clean_up(1201).hosts_archived, 0, "it replicates");
    hooks.data.lock().receiving.now = 0;
    assert_eq!(hosts.clean_up(1201).hosts_archived, 0, "somebody holds it");
    drop(pin);
    assert_eq!(hosts.clean_up(1201).hosts_archived, 1);
    assert_eq!(hooks.take(), ["archiving", "chart removed"]);
    assert!(host.flags().contains(HostFlags::ARCHIVED));
    assert!(host.variables.all().is_empty());
    assert_eq!(
        host.define_chart(&a_chart(), 1).err(),
        Some(DefineError::Closed)
    );
    assert_eq!(host.pin().unwrap().attach(1), Err(HostError::Archived));
    assert_eq!(
        hosts.clean_up(9000),
        CleanupReport::default(),
        "it has retention"
    );

    let pin = hosts.define_host(&spec, 9000).unwrap();
    assert!(Arc::ptr_eq(&pin, &host));
    assert_eq!(hooks.take(), ["revived"]);
    pin.attach(9000).unwrap();
    assert!(pin.define_chart(&a_chart(), 9000).is_ok());
}

#[test]
fn empty_and_ephemeral_hosts_are_deleted() {
    let hooks = Arc::new(Daemon::default());
    let (hosts, local, engine) = daemon(hooks.clone());
    let spec = host_spec(CHILD, "child", std::slice::from_ref(&engine));
    // nobody ever attached
    drop(hosts.define_host(&spec, 1000).unwrap());
    assert_eq!(hosts.clean_up(1201).hosts_archived, 1);
    assert_eq!(hosts.clean_up(1202).hosts_deleted, 1);
    assert!(hosts.all().len() == 1 && hosts.by_guid(&machine_guid(CHILD).unwrap()).is_none());
    assert_eq!(hooks.take().last().unwrap(), "removed false");

    *hooks.data.lock() = known_data();
    let pin = hosts.define_host(&spec, 1000).unwrap();
    pin.set_ephemeral(true);
    assert_eq!(pin.labels().get("_is_ephemeral").unwrap().as_str(), "true");
    drop(pin);
    assert_eq!(hosts.clean_up(1300).hosts_deleted, 0);
    assert_eq!(hosts.clean_up(1301).hosts_deleted, 1);

    let pin = hosts.define_host(&spec, 1000).unwrap();
    assert_eq!(hosts.remove_host(&pin), Err(HostError::Busy));
    let id = pin.attach(1000).unwrap();
    assert_eq!(hosts.remove_host(&pin), Err(HostError::Online));
    pin.detach(id, 1001);
    let host = Arc::clone(&pin);
    drop(pin);
    assert_eq!(hosts.remove_host(&host), Ok(()));
    assert_eq!(hosts.remove_host(&local), Err(HostError::Local));
    assert!(host.pin().is_none());
}

#[test]
fn hosts_of_the_database_wait_for_their_contexts() {
    let hooks = Arc::new(Daemon::default());
    let (hosts, _, engine) = daemon(hooks.clone());
    let spec = host_spec(CHILD, "child", std::slice::from_ref(&engine));
    let mut labels = Labels::default();
    labels.set("a", "b", LabelSource::CONFIG);
    let host = hosts
        .define_archived_host(&spec, labels, 700, 1000)
        .unwrap();
    assert_eq!((host.last_connected(), host.last_disconnected()), (700, 0));
    assert_eq!(hosts.define_host(&spec, 1000).err(), Some(HostError::Busy));
    host.clear_flags(HostFlags::PENDING_CONTEXT_LOAD);
    assert_eq!(hosts.clean_up(1_000_000), CleanupReport::default());

    // it comes back with other storage
    let ram = HostSpec {
        mode: DbMode::Ram,
        ..host_spec(CHILD, "child", &[engine])
    };
    hooks.take();
    let pin = hosts.define_host(&ram, 1000).unwrap();
    assert!(!Arc::ptr_eq(&pin, &host) && pin.mode == DbMode::Ram);
    assert_eq!(hooks.take(), ["removed true", "changed"]);
}

#[test]
fn virtual_nodes_belong_to_their_plugin() {
    let hooks = Arc::new(Daemon::default());
    let (hosts, local, engine) = daemon(hooks.clone());
    let child = hosts
        .define_host(&host_spec(NODE, "x", &[engine]), 1000)
        .unwrap();
    let id = child.attach(1000).unwrap();
    let mut labels = Labels::default();
    for (name, value) in [("_os", "WINDOWS"), ("_architecture", "arm"), ("mine", "1")] {
        labels.set(name, value, LabelSource::AUTO);
    }
    let refused = hosts.define_virtual_node(NODE, "node", &labels, 1000);
    assert_eq!(
        refused.err(),
        Some(HostError::Online),
        "the child did not go"
    );
    assert!(!child.is_virtual());
    *hooks.child.lock() = Some(id);
    let node = hosts
        .define_virtual_node(NODE, "node", &labels, 1000)
        .unwrap();
    assert!(node.is_virtual() && node.is_online());
    assert_eq!(child.attach(1000), Err(HostError::Local));

    let info = HostInfo::clone(&node.info());
    assert_eq!(
        [&*info.hostname, &info.os],
        ["node", "Netdata Virtual Host 1.0"]
    );
    assert_eq!(&*info.timezone, "Europe/Athens");
    assert_eq!(
        info.system.get(SystemField::HostOsName),
        Some("Microsoft Windows")
    );
    let get = |name: &str| node.labels().get(name).map(|value| value.to_string());
    assert_eq!(
        get("_collector_machine_guid").as_deref(),
        Some(&*local.machine_guid_text)
    );
    assert_eq!(get("_is_ephemeral").as_deref(), Some("false"));
    assert_eq!(get("mine").as_deref(), Some("1"));

    let mut other = Labels::default();
    other.set("_is_ephemeral", "yes", LabelSource::CONFIG);
    hosts
        .define_virtual_node(NODE, "node", &other, 1000)
        .unwrap();
    assert_eq!(
        (get("mine"), get("_is_ephemeral").as_deref()),
        (None, Some("true"))
    );
    assert!(node.info().ephemeral);

    drop(child);
    node.release_virtual();
    assert!(!node.is_online());
    hosts.clean_up(1_000_000);
    assert!(node.pin().unwrap().claim_virtual(1_000_000).is_ok());
    assert!(node.is_online());
}

/// The table of rrdhost-unittest.c.
#[test]
fn variables_in_labels() {
    let variable = |name: &str| match name {
        "VAR" => Some("value".to_string()),
        "OTHER" => Some("second".to_string()),
        "EMPTY" => Some(String::new()),
        _ => None,
    };
    for (text, expected) in [
        ("plain", "plain"),
        ("${VAR}", "value"),
        ("${VAR}-${OTHER}", "value-second"),
        ("a ${VAR} b", "a value b"),
        ("${UNSET}", ""),
        ("${UNSET:-fallback}", "fallback"),
        ("${EMPTY:-fallback}", "fallback"),
        ("${VAR:-fallback}", "value"),
        ("${}", ""),
        ("${:-fallback}", "fallback"),
        ("${UNSET:-a:-b}", "a:-b"),
        ("${UNSET:-${VAR}}", "${VAR}"),
        ("$notavar", "$notavar"),
        ("$$", "$$"),
        ("$", "$"),
        ("a ${VAR", "a ${VAR"),
    ] {
        assert_eq!(expand_variables(text, variable), expected, "{text}");
    }
}

/// `reloaded_labels_unittest()`, `system_info_publication_unittest()` and `is_parent_label_unittest()` in C.
#[test]
fn reloading_keeps_what_others_own() {
    let (_hosts, host, _) = daemon(Arc::new(()));
    let get = |name: &str| host.labels().get(name).map(|value| value.to_string());
    let mut system = SystemInfo::default();
    system.set(SystemField::HostOsName, Some("Debian"));
    system.set(SystemField::Architecture, Some("x86_64"));
    assert!(host.set_system(system.clone()));
    let from = HostLabels {
        configured: &[
            ("room", "${ROOM}"),
            ("gone", "1"),
            ("!!", "no name"),
            ("_os", "mine"),
        ],
        kubernetes: Some(&[("pod", "p1")]),
        streams_to: "parent:19999",
        ..HostLabels::default()
    };
    let variable = |_: &str| Some("kitchen".to_string());
    host.reload_labels(&from, variable);
    assert_eq!(get("room").as_deref(), Some("kitchen"));
    assert_eq!(get("pod").as_deref(), Some("p1"));
    assert_eq!(
        get("_os").as_deref(),
        Some("linux"),
        "the daemon knows better"
    );
    assert_eq!(get("_os_name").as_deref(), Some("Debian"));
    assert_eq!(get("_hostname").as_deref(), Some("here"));
    assert_eq!(get("_is_parent").as_deref(), Some("false"));
    assert!(host.set_is_parent(true) && !host.set_is_parent(true));

    host.change_labels(|labels| {
        labels.set("_stream_egress_iface", "eth0", LabelSource::AUTO);
        labels.set("room", "cloud", LabelSource::ACLK);
    });
    let from = HostLabels {
        configured: &[("room", "${ROOM}")],
        is_parent: true,
        ..HostLabels::default()
    };
    host.reload_labels(&from, variable);
    assert_eq!(get("gone"), None);
    assert_eq!(get("_streams_to"), None);
    assert_eq!(
        get("pod").as_deref(),
        Some("p1"),
        "Kubernetes did not answer"
    );
    assert_eq!(get("room").as_deref(), Some("cloud"));
    assert_eq!(get("_stream_egress_iface").as_deref(), Some("eth0"));
    assert_eq!(get("_is_parent").as_deref(), Some("true"));
    assert!(!host.reload_labels(&from, variable), "nothing changed");

    host.clear_flags(HostFlags::METADATA_INFO | HostFlags::METADATA_LABELS);
    system.set(SystemField::Architecture, None);
    assert!(host.set_system(system.clone()));
    assert!(
        host.flags()
            .contains(HostFlags::METADATA_INFO | HostFlags::METADATA_LABELS)
    );
    assert_eq!(get("_architecture"), None);
    assert!(!host.set_system(system));
}

#[test]
fn status_follows_the_connection() {
    let hooks = Arc::new(Daemon::default());
    let (hosts, local, engine) = daemon(hooks.clone());
    let started = 1000;
    let status = local.status(2000, started);
    assert_eq!(
        (status.ingest, status.ingest_type),
        (IngestStatus::Initializing, IngestType::Localhost)
    );
    *hooks.data.lock() = known_data();
    let status = local.status(2000, started);
    assert_eq!(
        (status.ingest, status.since, status.last_time),
        (IngestStatus::Online, 1000, 2000)
    );
    assert!(status.is_live && status.is_database_online);

    let mut system = SystemInfo::default();
    system.hops = 2;
    let spec = HostSpec {
        system: Arc::new(system),
        ..host_spec(CHILD, "child", &[engine])
    };
    let pin = hosts.define_host(&spec, 1500).unwrap();
    let status = pin.status(2000, started);
    assert_eq!(
        (status.ingest, status.ingest_type),
        (IngestStatus::Archived, IngestType::Archived)
    );
    assert_eq!((status.since, status.last_time), (900, 900));
    let id = pin.attach(1600).unwrap();
    let status = pin.status(2000, started);
    assert_eq!(
        (status.ingest, status.ingest_type),
        (IngestStatus::Online, IngestType::Child)
    );
    assert_eq!((status.since, status.hops), (1600, 2));
    hooks.data.lock().receiving = Replicating { now: 1, started: 4 };
    let status = pin.status(2000, started);
    assert_eq!(status.ingest, IngestStatus::Replicating);
    assert_eq!(status.data.receiving.completion(), 75.0);
    pin.detach(id, 1700);
    let status = pin.status(2000, started);
    assert_eq!((status.ingest, status.since), (IngestStatus::Offline, 1700));

    let counts = hosts.counts();
    assert_eq!((counts.hosts, counts.receiving, counts.archived), (2, 0, 1));
    assert_eq!((counts.collected_metrics, counts.metrics), (8, 20));
    assert!(Replicating { now: 2, started: 1 }.completion().is_nan());
    assert_eq!(Replicating::default().completion(), 100.0);
}

#[test]
fn the_report_estimates_retention() {
    let report = |statistics| {
        let engine = Arc::new(Engine {
            statistics,
            ..Engine::default()
        });
        let hosts = Hosts::new(settings(), Arc::new(()));
        hosts
            .define_localhost(&host_spec(LOCAL, "", &[engine]), 1)
            .unwrap();
        hosts.retention_report(1_000_000)[0]
    };
    let day = 86400;
    let used = TierStatistics {
        disk_used: 25,
        disk_max: 100,
        first_time: Some(1_000_000 - 10 * day),
        ..TierStatistics::default()
    };
    let tier = report(used);
    assert_eq!((tier.retention, tier.disk_percent), (10 * day, 25.0));
    assert_eq!(
        tier.limits.unwrap(),
        TierLimits {
            requested: 0,
            expected: 40 * day
        }
    );
    let tier = report(TierStatistics {
        max_retention: Some(14 * day),
        ..used
    });
    assert_eq!(tier.limits.unwrap().expected, 14 * day);
    // unlimited: what the disk can still take counts
    let tier = report(TierStatistics {
        disk_max: 0,
        disk_free: u64::MAX / 2,
        ..used
    });
    assert_eq!(tier.limits.unwrap().expected, 25 * 365 * day);
    assert_eq!(report(TierStatistics::default()).limits, None);
    assert_eq!(TierReport::text(61 * day + 1), "2mo2d");
    assert_eq!(TierReport::text(2 * day - 1), "2d");
    assert_eq!(TierReport::text(61), "2m");
}

/// What the hook of a test does.
type Act<T> = Mutex<Option<Box<dyn Fn(&Arc<Host>) -> T + Send>>>;

/// Runs what a test gives it, while the model works.
#[derive(Default)]
struct Acting {
    revived: Act<()>,
    disconnect: Act<()>,
    lines: Mutex<Vec<&'static str>>,
}
impl Hooks for Acting {
    fn host_changed(&self, _: &Arc<Host>) {
        self.lines.lock().push("changed");
    }
    fn host_removed(&self, host: &Arc<Host>, _: bool) {
        assert!(host.flags().contains(HostFlags::REMOVED));
        self.lines.lock().push("removed");
    }
    fn host_revived(&self, host: &Arc<Host>) {
        if let Some(act) = &*self.revived.lock() {
            act(host);
        }
    }
    fn disconnect_child(&self, host: &Arc<Host>) {
        if let Some(act) = &*self.disconnect.lock() {
            act(host);
        }
    }
}

/// A deadlock fails the test instead of stopping it.
fn within_seconds(test: impl FnOnce() + Send + 'static) {
    let (done, wait) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        test();
        let _ = done.send(());
    });
    let ended = wait.recv_timeout(std::time::Duration::from_secs(20));
    assert_ne!(
        ended,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        "deadlock"
    );
    if let Err(failure) = thread.join() {
        std::panic::resume_unwind(failure);
    }
}
fn wait_until(condition: impl Fn() -> bool) {
    while !condition() {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn only_the_owner_describes_a_host() {
    let hooks = Arc::new(Daemon::default());
    let (hosts, local, engine) = daemon(hooks.clone());
    let engines = std::slice::from_ref(&engine);
    let before = local.info().clone();
    let refused = hosts.define_host(&host_spec(LOCAL, "thief", engines), 1000);
    assert_eq!(refused.err(), Some(HostError::Local));
    assert_eq!(*local.info(), before);

    let first = hosts.define_host(&host_spec(CHILD, "first", engines), 1000);
    let first = first.unwrap();
    // a second one with the same identity comes in between, and is too late
    let second = hosts.define_host(&host_spec(CHILD, "second", engines), 1000);
    let second = second.unwrap();
    let id = first.attach(1000).unwrap();
    assert_eq!(&*first.info().hostname, "first");
    assert_eq!(second.attach(1000), Err(HostError::Online));
    hooks.take();
    let refused = hosts.define_host(&host_spec(CHILD, "thief", engines), 1000);
    assert_eq!(refused.err(), Some(HostError::Online));
    let labels = Labels::default();
    let refused = hosts.define_virtual_node(CHILD, "thief", &labels, 1000);
    assert_eq!(refused.err(), Some(HostError::Online));
    assert_eq!(&*first.info().hostname, "first");
    assert_eq!(&*first.info().os, "linux");
    assert!(hooks.take().is_empty());

    // what the owner changed stays when it attaches again
    first.change_info(|info| info.hostname = "renamed".into());
    first.detach(id, 1001);
    let id = first.attach(1002).unwrap();
    assert_eq!(&*first.info().hostname, "renamed");
    first.detach(id, 1003);

    hosts.define_virtual_node(NODE, "node", &labels, 1).unwrap();
    let refused = hosts.define_host(&host_spec(NODE, "thief", engines), 1000);
    assert_eq!(refused.err(), Some(HostError::Local));
    let node = hosts.define_virtual_node(NODE, "new", &labels, 1).unwrap();
    assert_eq!(&*node.info().hostname, "new", "its plugin may");
}

#[test]
fn a_child_that_connects_brings_its_charts_back() {
    let (hosts, _, engine) = daemon(Arc::new(()));
    let spec = host_spec(CHILD, "child", &[engine]);
    let pin = hosts.define_host(&spec, 1000).unwrap();
    let id = pin.attach(1000).unwrap();
    let kept = pin.define_chart(&a_chart(), 1000).unwrap();
    let other = ChartSpec {
        id: "other",
        ..a_chart()
    };
    let gone = pin.define_chart(&other, 1000).unwrap();
    for chart in [&kept, &gone] {
        chart.set_flags(ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS);
    }
    pin.detach(id, 1010);
    let is_obsolete = |chart: &Chart| chart.flags().contains(ChartFlags::OBSOLETE);
    assert!(
        !is_obsolete(&kept) && !kept.is_replicating(),
        "viewers see it"
    );

    // work of the child before that still has a chart: no waiting for it
    let locked = kept.lock_collection();
    assert_eq!(pin.attach(1020), Err(HostError::Busy));
    drop(locked);
    kept.set_flags(ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS);
    pin.attach(1020).unwrap();
    assert!(is_obsolete(&kept) && is_obsolete(&gone) && !kept.is_replicating());
    pin.define_chart(&a_chart(), 1020).unwrap();
    assert!(!is_obsolete(&kept));
    assert_eq!(hosts.clean_up(1121).charts, 1);
    assert!(pin.chart_by_id("a.other").is_none() && pin.chart_by_id("a.b").is_some());
}

#[test]
fn nobody_waits_for_the_work_of_an_owner_that_goes() {
    within_seconds(|| {
        let (hosts, _, engine) = daemon(Arc::new(()));
        let spec = host_spec(CHILD, "child", &[engine]);
        let pin = hosts.define_host(&spec, 1000).unwrap();
        let labels = Labels::default();
        let define_node = |now| hosts.define_virtual_node(CHILD, "node", &labels, now);

        let id = pin.attach(1000).unwrap();
        let work = pin.connection.acquire(id).unwrap();
        std::thread::scope(|scope| {
            let end = scope.spawn(|| pin.detach(id, 1001));
            wait_until(|| pin.connection.acquire(id).is_none());
            // the work itself may do this
            assert_eq!(hosts.define_host(&spec, 1).err(), Some(HostError::Busy));
            assert_eq!(pin.attach(1), Err(HostError::Busy));
            assert_eq!(define_node(1).err(), Some(HostError::Busy));
            assert!(!pin.detach(id, 1), "another one ends it");
            assert_eq!(hosts.remove_host(&pin), Err(HostError::Online));
            drop(work);
            assert!(end.join().unwrap());
        });
        assert_eq!((pin.last_disconnected(), pin.is_online()), (1001, false));

        let node = define_node(1002).unwrap();
        let id = node.connection.id();
        let work = node.connection.acquire(id).unwrap();
        std::thread::scope(|scope| {
            let end = scope.spawn(|| node.release_virtual());
            wait_until(|| node.connection.acquire(id).is_none());
            assert_eq!(pin.claim_virtual(1), Err(HostError::Busy));
            assert_eq!(hosts.define_host(&spec, 1).err(), Some(HostError::Local));
            node.release_virtual();
            drop(work);
            end.join().unwrap();
        });
        assert!(!node.is_virtual() && !node.is_online());
        assert!(pin.attach(1003).is_ok());
    });
}

#[test]
fn one_claim_at_a_time() {
    within_seconds(|| {
        let hooks = Arc::new(Acting::default());
        let (hosts, _, engine) = daemon(hooks.clone());
        let spec = host_spec(CHILD, "child", &[engine]);
        let pin = hosts.define_host(&spec, 1000).unwrap();
        let id = pin.attach(1000).unwrap();
        let checks = move |host: &Arc<Host>| {
            let pin = host.pin().unwrap();
            assert_eq!(pin.claim_virtual(1), Err(HostError::Busy));
            assert_eq!(pin.attach(1), Err(HostError::Local));
            // there is nothing to release yet
            host.release_virtual();
            assert!(host.detach(id, 1001));
            assert_eq!(pin.attach(1), Err(HostError::Local));
            host.release_virtual();
        };
        *hooks.disconnect.lock() = Some(Box::new(checks));
        assert_eq!(pin.claim_virtual(1002), Ok(()));
        let online = HostFlags::VIRTUAL | HostFlags::COLLECTOR_ONLINE;
        assert!(pin.flags().contains(online));
        assert_eq!(pin.claim_virtual(1003), Ok(()), "it goes on");
        pin.release_virtual();
        assert!(!pin.flags().intersects(online));

        // a hook that panics leaves the host usable
        pin.attach(1004).unwrap();
        *hooks.disconnect.lock() = Some(Box::new(|_| panic!("on purpose")));
        let claim = std::panic::AssertUnwindSafe(|| pin.claim_virtual(1));
        assert!(std::panic::catch_unwind(claim).is_err());
        assert_eq!(pin.attach(1), Err(HostError::Online));
    });
}

#[test]
fn a_host_opens_after_its_subsystems_are_ready() {
    within_seconds(|| {
        let hooks = Arc::new(Acting::default());
        let (hosts, _, engine) = daemon(hooks.clone());
        let engines = [engine];
        let old = host_spec(CHILD, "old", &engines);
        let host = hosts.define_archived_host(&old, Labels::default(), 1, 1);
        let host = host.unwrap();
        host.clear_flags(HostFlags::PENDING_CONTEXT_LOAD);
        let weak = Arc::downgrade(&hosts);
        let checks = move |host: &Arc<Host>| {
            assert_eq!(&*host.info().hostname, "new", "it has its new name");
            assert!(host.flags().contains(HostFlags::ARCHIVED));
            let early = host.define_chart(&a_chart(), 1);
            assert_eq!(early.err(), Some(DefineError::Closed));
            let pin = host.pin().unwrap();
            assert_eq!(pin.attach(1), Err(HostError::Busy));
            assert_eq!(pin.claim_virtual(1), Err(HostError::Busy));
            let again = weak.upgrade().unwrap().define_host(&old_spec(), 1);
            assert_eq!(again.err(), Some(HostError::Busy));
        };
        fn old_spec() -> HostSpec<'static> {
            host_spec(CHILD, "other", &[])
        }
        *hooks.revived.lock() = Some(Box::new(checks));
        let new = host_spec(CHILD, "new", &engines);
        let pin = hosts.define_host(&new, 1000).unwrap();
        assert!(!pin.flags().contains(HostFlags::ARCHIVED));
        assert!(pin.define_chart(&a_chart(), 1).is_ok() && pin.attach(1).is_ok());
    });
}

#[test]
fn nothing_is_told_of_a_host_that_was_removed() {
    let hooks = Arc::new(Acting::default());
    let (hosts, _, engine) = daemon(hooks.clone());
    let spec = host_spec(CHILD, "child", &[engine]);
    let host = Arc::clone(&*hosts.define_host(&spec, 1000).unwrap());
    assert!(!host.flags().contains(HostFlags::REMOVED));
    hooks.lines.lock().clear();
    hosts.remove_host(&host).unwrap();
    host.change_labels(|labels| labels.set("a", "b", LabelSource::AUTO));
    host.change_info(|info| info.hostname = "x".into());
    assert_eq!(*hooks.lines.lock(), ["removed"]);
}

#[test]
fn the_cleanup_does_not_wait_for_a_locked_chart() {
    within_seconds(|| {
        let (hosts, _, engine) = daemon(Arc::new(()));
        let spec = host_spec(CHILD, "child", &[engine]);
        let pin = hosts.define_host(&spec, 1000).unwrap();
        let id = pin.attach(1000).unwrap();
        let used = pin.define_chart(&a_chart(), 1000).unwrap();
        let other = ChartSpec {
            id: "other",
            ..a_chart()
        };
        let free = pin.define_chart(&other, 1000).unwrap();
        pin.detach(id, 1000);
        let host = Arc::clone(&pin);
        drop(pin);
        let is_obsolete = |chart: &Chart| chart.flags().contains(ChartFlags::OBSOLETE);

        let locked = used.lock_collection();
        assert_eq!(hosts.clean_up(1101).hosts_archived, 0);
        assert!(!is_obsolete(&used) && is_obsolete(&free));
        assert_eq!(hosts.clean_up(5000).hosts_archived, 0, "it is in use");
        assert_eq!(hosts.remove_host(&host), Err(HostError::Busy));
        drop(hosts.define_host(&spec, 5000).unwrap());
        drop(locked);
        assert_eq!(hosts.clean_up(5000).hosts_archived, 1);
        assert!(is_obsolete(&used) && host.charts().is_empty());
    });
}

#[test]
fn collection_ends_for_one_host_and_for_all() {
    let (hosts, local, engine) = daemon(Arc::new(()));
    let spec = host_spec(CHILD, "child", std::slice::from_ref(&engine));
    let archived = host_spec(NODE, "archived", std::slice::from_ref(&engine));
    let old = hosts.define_archived_host(&archived, Labels::default(), 1, 1);
    old.unwrap().clear_flags(HostFlags::PENDING_CONTEXT_LOAD);
    let pin = hosts.define_host(&spec, 1000).unwrap();
    pin.attach(1000).unwrap();
    let define = |host: &Arc<Host>, id| {
        let spec = ChartSpec { id, ..a_chart() };
        let chart = host.define_chart(&spec, 1000)?;
        chart.define_dimension(
            &DimensionSpec {
                id: "d",
                ..DimensionSpec::default()
            },
            1000,
        )?;
        Ok(chart)
    };
    let of_child = define(&pin, "b").unwrap();
    let ours = define(&local, "b").unwrap();
    assert!(collect(&of_child, 1000) && collect(&ours, 1000));

    pin.end_collection();
    assert!(!collect(&of_child, 1001) && collect(&ours, 1001));
    assert_eq!(define(&pin, "new").err(), Some(DefineError::Closed));
    assert!(define(&local, "new").is_ok());
    assert!(pin.chart_by_id("a.b").is_some(), "queries go on");

    hosts.end_collection();
    assert!(!collect(&ours, 1002));
    assert_eq!(define(&local, "newer").err(), Some(DefineError::Closed));
    for spec in [
        &spec,
        &archived,
        &host_spec("44444444-4444-4444-4444-444444444444", "x", &[engine]),
    ] {
        assert_eq!(hosts.define_host(spec, 1).err(), Some(HostError::Busy));
    }
}

/// Without the hooks nobody would hear of the host, so it must not exist.
#[test]
fn there_is_no_host_before_the_hooks() {
    let engine = Arc::new(Engine::default());
    let own = host_spec(LOCAL, "here", std::slice::from_ref(&engine));
    let child = host_spec(CHILD, "child", std::slice::from_ref(&engine));
    let hosts = Hosts::unconnected(settings());
    let too_early = [
        hosts.define_localhost(&own, 1).err(),
        hosts.define_host(&child, 1).err(),
        hosts
            .define_archived_host(&child, Labels::default(), 0, 1)
            .err(),
    ];
    assert_eq!(too_early, [Some(HostError::Unconnected); 3]);
    assert!(hosts.localhost().is_none() && hosts.all().is_empty());
    assert_eq!(hosts.stored_points(), [0; nd_base::STORAGE_TIERS]);

    let hooks = Arc::new(Daemon::default());
    assert_eq!(hosts.connect(hooks.clone()), Ok(()));
    let local = hosts.define_localhost(&own, 1).unwrap();
    assert_eq!(hooks.take(), ["changed"]);
    let others = Arc::new(Daemon::default());
    assert_eq!(hosts.connect(others.clone()), Err(crate::AlreadyConnected));
    hosts.define_host(&child, 1).unwrap();
    local.set_variable("cores", 4.0);
    assert!(others.take().is_empty());
}
