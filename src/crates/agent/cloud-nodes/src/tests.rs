// SPDX-License-Identifier: GPL-3.0-or-later
//! The life of nodes with a clock that the tests move, and a connection that remembers what it was given.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

use nd_base::DbMode;
use nd_cloud::proto::{
    ContextsCheckpoint, CreateNodeInstanceResult, StartAlarmStreaming, StopStreamingContexts,
};
use nd_cloud::{Agent, AlertSync, Inbound, Link, Outbound, SendError};
use nd_functions::{
    Access, Definition, Functions, Invocation, Limits, Origin, Provider, Responder,
};
use nd_metadata::Write;
use nd_model::{
    ChartSpec, DimensionSpec, Hooks, Host, HostData, HostError, HostSpec, Hosts, Replicating,
    SlotId,
};
use netdata_health_engine::cloud::Request;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::line::Line;
use crate::*;

const LOCAL: Uuid = Uuid::from_u128(1);

/// What was sent, without what the connection adds.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Sent {
    Create(Uuid),
    State {
        id: Uuid,
        live: bool,
        queryable: bool,
        functions: bool,
    },
    Info {
        id: Uuid,
        child: bool,
        version: String,
        labels: Vec<(String, String)>,
    },
    Collectors(Uuid, Vec<(String, String)>),
    Manifest(Uuid, Vec<String>),
    Contexts(String),
}

fn state(id: Uuid, live: bool) -> Sent {
    Sent::State {
        id,
        live,
        queryable: true,
        functions: false,
    }
}

#[derive(Default)]
struct Wire {
    link: Mutex<Link>,
    is_limited: AtomicBool,
    has_old_cloud: AtomicBool,
    is_backed_up: AtomicBool,
    has_proxy: AtomicBool,
    refuses: Mutex<Option<SendError>>,
    /// The next message panics.
    fails_once: AtomicBool,
    sent: Mutex<Vec<Sent>>,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

impl Line for Wire {
    fn link(&self) -> Link {
        *self.link.lock()
    }
    fn takes_data(&self) -> bool {
        self.link.lock().online && !self.is_limited.load(SeqCst)
    }
    fn takes_manifests(&self) -> bool {
        !self.has_old_cloud.load(SeqCst)
    }
    fn is_backed_up(&self) -> bool {
        self.is_backed_up.load(SeqCst)
    }
    fn proxy_label(&self) -> &'static str {
        if self.has_proxy.load(SeqCst) {
            "HTTP"
        } else {
            "none"
        }
    }
    fn send(&self, message: Outbound<'_>) -> Result<(), SendError> {
        assert!(!self.fails_once.swap(false, SeqCst), "a fault on purpose");
        if !self.link.lock().online {
            return Err(SendError::Offline);
        }
        if let Some(error) = *self.refuses.lock() {
            return Err(error);
        }
        let sent = match message {
            Outbound::CreateNodeInstance { machine_guid, .. } => {
                Sent::Create(machine_guid.parse().unwrap())
            }
            Outbound::NodeConnection {
                node_id,
                live,
                queryable,
                capabilities,
                ..
            } => Sent::State {
                id: node_id,
                live,
                queryable,
                functions: capabilities.functions,
            },
            Outbound::NodeInfo {
                node_id,
                child,
                info,
                ..
            } => Sent::Info {
                id: node_id,
                child,
                version: text(info.version),
                labels: info
                    .host_labels
                    .iter()
                    .map(|(name, value)| (text(name), text(value)))
                    .collect(),
            },
            Outbound::NodeCollectors {
                node_id,
                collectors,
            } => Sent::Collectors(
                node_id,
                collectors
                    .iter()
                    .map(|c| (text(c.plugin), text(c.module)))
                    .collect(),
            ),
            Outbound::NodeManifest { node_id, functions } => {
                Sent::Manifest(node_id, functions.iter().map(|f| text(f.name)).collect())
            }
            Outbound::ContextsSnapshot(m) => Sent::Contexts(format!("{m:?}")),
            Outbound::ContextsUpdated(m) => Sent::Contexts(format!("{m:?}")),
            other => panic!("not expected: {other:?}"),
        };
        self.sent.lock().push(sent);
        Ok(())
    }
}

#[derive(Default)]
struct FakeDaemon {
    writes: Mutex<Vec<Write>>,
    told: Mutex<Vec<Uuid>>,
}

impl Daemon for FakeDaemon {
    fn ml_capable(&self) -> bool {
        true
    }
    fn ml_enabled(&self, host: &Host) -> bool {
        host.is_localhost
    }
    fn child_has_functions(&self, _: &Host) -> bool {
        false
    }
    fn store(&self, write: Write) {
        self.writes.lock().push(write);
    }
    fn tell_child(&self, host: &Arc<Host>) {
        self.told.lock().push(host.machine_guid);
    }
}

#[derive(Default)]
struct FakeContexts {
    checks: Mutex<Vec<(Uuid, Option<u64>)>>,
    stops: Mutex<HashSet<Uuid>>,
    /// Runs once, at the next new node id.
    on_renamed: Mutex<Option<Meanwhile>>,
}

/// What another thread does at a given moment.
type Meanwhile = Box<dyn FnOnce() + Send>;

impl Contexts for FakeContexts {
    fn check(&self, host: &Uuid, version_hash: Option<u64>) {
        self.checks.lock().push((*host, version_hash));
    }
    fn stop(&self, host: &Uuid) {
        self.stops.lock().insert(*host);
    }
    fn renamed(&self, _: &Host) {
        let meanwhile = self.on_renamed.lock().take();
        if let Some(meanwhile) = meanwhile {
            meanwhile();
        }
    }
}

#[derive(Default)]
struct FakeAlerts(Mutex<Vec<Request>>);

impl Alerts for FakeAlerts {
    fn ask(&self, request: Request) {
        self.0.lock().push(request);
    }
    fn shown(&self, _: &Host) -> AlertSync {
        AlertSync {
            updates: true,
            checkpoints: 1,
            alerts: 2,
            snapshots: 3,
            version: 4,
        }
    }
    fn is_on(&self, host: &Host) -> bool {
        host.is_localhost
    }
}

/// The hooks of the model. Hosts have data at once, and replicate while they are in the set.
struct Subsystems {
    nodes: Arc<Nodes>,
    replicating: Mutex<HashSet<Uuid>>,
    /// Those that have no data yet.
    empty: Mutex<HashSet<Uuid>>,
    /// Runs once, during the next removal: Cloud knows, the host is still listed.
    during_removal: Mutex<Option<Meanwhile>>,
}

impl Hooks for Subsystems {
    fn host_changed(&self, host: &Arc<Host>) {
        self.nodes.host_changed(host);
    }
    fn host_archiving(&self, host: &Arc<Host>) {
        self.nodes.host_archiving(host);
    }
    fn host_removed(&self, host: &Arc<Host>, replaced: bool) {
        self.nodes.host_removed(host, replaced);
        let meanwhile = self.during_removal.lock().take();
        if let Some(meanwhile) = meanwhile {
            meanwhile();
        }
    }
    fn host_data(&self, host: &Host) -> HostData {
        if self.empty.lock().contains(&host.machine_guid) {
            return HostData::default();
        }
        HostData {
            retention: Some(nd_storage::Retention { first: 1, last: 2 }),
            metrics: 1,
            instances: 1,
            contexts: 1,
            collected_metrics: 1,
            receiving: Replicating {
                now: u32::from(self.replicating.lock().contains(&host.machine_guid)) as _,
                ..Replicating::default()
            },
            ..HostData::default()
        }
    }
}

struct World {
    nodes: Arc<Nodes>,
    hosts: Arc<Hosts>,
    local: Arc<Host>,
    hooks: Arc<Subsystems>,
    wire: Arc<Wire>,
    daemon: Arc<FakeDaemon>,
    contexts: Arc<FakeContexts>,
    alerts: Arc<FakeAlerts>,
    millis: Arc<AtomicU64>,
    attached: Mutex<HashMap<Uuid, u32>>,
}

fn spec<'a>(guid: &'a str, hostname: &'a str) -> HostSpec<'a> {
    HostSpec {
        machine_guid: guid,
        hostname,
        registry_hostname: "",
        os: "linux",
        timezone: "UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2-of-child",
        update_every: 1,
        ephemeral: false,
        system: Arc::default(),
        mode: DbMode::Ram,
        history: 3600,
        tiers: Box::new([]),
    }
}

impl World {
    /// Unclaimed when `claim` is none. The database knows it already when `is_stored`.
    fn new(claim: Option<Uuid>, is_stored: bool) -> Self {
        let world = Self::starting(claim.filter(|_| is_stored));
        world.join();
        if let Some(claim) = claim {
            world.claim(claim);
        }
        world
    }

    /// As the daemon is before the nodes are joined: this agent has its host, and there is no connection.
    fn starting(stored_claim: Option<Uuid>) -> Self {
        let millis = Arc::new(AtomicU64::new(0));
        let daemon = Arc::new(FakeDaemon::default());
        let settings = Settings {
            version: "v2-of-parent".into(),
            release_channel: "nightly".into(),
            custom_info: String::new(),
            started: 1000,
            stored_claim,
        };
        let clock = {
            let millis = millis.clone();
            Box::new(move || Duration::from_millis(millis.load(SeqCst)))
        };
        let hosts = Hosts::unconnected(nd_model::Settings::default());
        let nodes = Arc::new(Nodes::with_clock(settings, daemon.clone(), &hosts, clock));
        let hooks = Arc::new(Subsystems {
            nodes: nodes.clone(),
            replicating: Mutex::default(),
            empty: Mutex::default(),
            during_removal: Mutex::default(),
        });
        hosts.connect(hooks.clone()).unwrap();
        let guid = LOCAL.to_string();
        let local = hosts.define_localhost(&spec(&guid, "here"), 1000).unwrap();
        let wire = Arc::new(Wire::default());
        let contexts = Arc::new(FakeContexts::default());
        let alerts = Arc::new(FakeAlerts::default());
        Self {
            nodes,
            hosts,
            local,
            hooks,
            wire,
            daemon,
            contexts,
            alerts,
            millis,
            attached: Mutex::default(),
        }
    }

    fn join(&self) {
        let contexts: Arc<dyn Contexts> = self.contexts.clone();
        let alerts: Arc<dyn Alerts> = self.alerts.clone();
        self.nodes
            .join_line(self.wire.clone(), &contexts, Some(&alerts));
    }

    /// Claimed, online, and Cloud knows this agent.
    fn known(claim: Uuid) -> Self {
        let world = Self::new(Some(claim), true);
        world.local.node_id.store(Some(Arc::new(id(1))));
        world.connect();
        world.pass_time(45_000);
        world.take();
        world
    }

    fn claim(&self, claim: Uuid) {
        self.nodes.claim_id_changed(Some(claim));
    }

    fn connect(&self) {
        let mut link = self.wire.link.lock();
        link.online = true;
        link.connection += 1;
    }

    fn disconnect(&self) {
        self.wire.link.lock().online = false;
        self.nodes.look();
    }

    /// The thread, for so long.
    fn pass_time(&self, millis: u64) {
        let until = self.millis.load(SeqCst) + millis;
        loop {
            let next = self
                .nodes
                .look()
                .map_or(u64::MAX, |at| at.as_millis() as u64);
            let now = self.millis.load(SeqCst);
            if next > until || now >= until {
                break;
            }
            self.millis.store(next.max(now + 1), SeqCst);
        }
        self.millis.store(until, SeqCst);
        self.nodes.look();
    }

    fn take(&self) -> Vec<Sent> {
        std::mem::take(&mut self.wire.sent.lock())
    }

    fn states(&self) -> Vec<Sent> {
        let mut all = self.take();
        all.retain(|sent| matches!(sent, Sent::State { .. } | Sent::Create(_)));
        all
    }

    fn registered(&self, guid: Uuid, node: Uuid) {
        self.nodes.obey(Inbound::CreateNodeInstanceResult(
            CreateNodeInstanceResult {
                node_id: node.to_string(),
                machine_guid: guid.to_string(),
            },
        ));
    }

    fn child(&self, number: u128) -> Arc<Host> {
        let guid = Uuid::from_u128(number).to_string();
        let hostname = format!("child{number}");
        let pin = self
            .hosts
            .define_host(&spec(&guid, &hostname), 1000)
            .unwrap();
        let connection = pin.attach(1000).unwrap();
        self.attached.lock().insert(pin.machine_guid, connection);
        let host = self.hosts.by_guid(&pin.machine_guid).unwrap();
        self.nodes.child_connected(&host);
        host
    }

    /// A child that Cloud knows, with nothing left to tell.
    fn known_child(&self, number: u128) -> Arc<Host> {
        let host = self.child(number);
        host.node_id.store(Some(Arc::new(id(number))));
        self.pass_time(45_000);
        self.take();
        host
    }

    fn leave(&self, host: &Arc<Host>, delay: u64) {
        let connection = self.attached.lock()[&host.machine_guid];
        assert!(host.pin().unwrap().detach(connection, now_s()));
        self.nodes
            .child_disconnected(host, Duration::from_millis(delay));
    }

    fn remove(&self, host: &Arc<Host>) {
        self.hosts.remove_host(host).unwrap();
    }

    fn check(&self, claim: Uuid, node: Uuid, version_hash: u64) {
        self.nodes
            .obey(Inbound::ContextsCheckpoint(ContextsCheckpoint {
                claim_id: claim.to_string(),
                node_id: node.to_string(),
                version_hash,
            }));
    }
}

fn now_s() -> nd_base::Seconds {
    wall_clock().as_secs() as nd_base::Seconds
}

/// The node id of a host in these tests.
fn id(number: u128) -> Uuid {
    Uuid::from_u128(0xf000 + number)
}

fn claim(number: u128) -> Uuid {
    Uuid::from_u128(0xc000 + number)
}

#[test]
fn what_happens_while_the_daemon_starts_is_told_later() {
    let world = World::starting(Some(claim(1)));
    world.local.node_id.store(Some(Arc::new(id(1))));
    let child = world.child(2);
    child.node_id.store(Some(Arc::new(id(2))));
    assert_eq!(world.nodes.local_node_id(), Some(id(1)));
    assert_eq!(world.nodes.contexts_state(), nd_contexts::Cloud::Offline);
    assert!(world.nodes.update_node_info().contains("not connected"));

    world.join();
    world.connect();
    world.pass_time(1000);
    assert_eq!(world.states(), [state(id(2), true)]);
}

#[test]
fn the_first_claim_introduces_this_agent() {
    let world = World::new(Some(claim(1)), false);
    assert_eq!(
        *world.daemon.writes.lock(),
        [
            Write::InvalidateNodeIds {
                host: LOCAL,
                claim_id: Some(claim(1))
            },
            Write::ClaimId {
                host: LOCAL,
                claim_id: Some(claim(1))
            }
        ]
    );
    let labels = world.local.labels().clone();
    let value = |name| labels.get(name).map(|value| value.to_string());
    assert_eq!(value("_aclk_available").as_deref(), Some("true"));
    assert_eq!(value("_aclk_proxy").as_deref(), Some("none"));
    assert_eq!(value("_mqtt_version").as_deref(), Some("5"));
    assert_eq!(
        value("_aclk_ng_new_cloud_protocol").as_deref(),
        Some("true")
    );

    world.connect();
    world.pass_time(5000);
    assert_eq!(world.take(), [], "Cloud may ask first");

    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(1000);
    assert_eq!(world.take(), [Sent::Create(LOCAL)]);
    world.pass_time(8000);
    assert_eq!(world.take(), [], "nothing is told of a node without an id");

    world.registered(LOCAL, id(1));
    let stored = Write::NodeId {
        host: LOCAL,
        node_id: Some(id(1)),
    };
    assert_eq!(world.daemon.writes.lock().last(), Some(&stored));
    assert_eq!(world.nodes.local_node_id(), Some(id(1)));
    world.pass_time(5000);
    let sent = world.take();
    let online = Sent::State {
        id: id(1),
        live: true,
        queryable: true,
        functions: true,
    };
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent.contains(&online));
    let Some(Sent::Info { child, version, .. }) =
        sent.iter().find(|s| matches!(s, Sent::Info { .. }))
    else {
        panic!("no info in {sent:?}");
    };
    assert_eq!((*child, version.as_str()), (false, "v2-of-parent"));

    world.pass_time(40_000);
    assert_eq!(
        world.take(),
        [
            online,
            Sent::Manifest(id(1), vec![]),
            Sent::Collectors(id(1), vec![])
        ]
        .map(|sent| sent)
        .to_vec()
    );
    // Cloud repeats itself: the id is not stored again
    let writes = world.daemon.writes.lock().len();
    world.registered(LOCAL, id(1));
    assert_eq!(world.daemon.writes.lock().len(), writes);
    assert_eq!(*world.daemon.told.lock(), Vec::<Uuid>::new());
}

#[test]
fn nodes_are_introduced_although_cloud_never_asks() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    world.claim(claim(2));
    world.connect();
    world.pass_time(9000);
    assert_eq!(world.take(), []);
    world.pass_time(3000);
    let sent = world.take();
    assert_eq!(sent.len(), 2, "{sent:?}");
    for guid in [LOCAL, child.machine_guid] {
        assert!(sent.contains(&Sent::Create(guid)));
    }
}

#[test]
fn an_id_that_does_not_come_is_asked_for_again_ever_more_slowly() {
    let world = World::new(Some(claim(1)), false);
    world.connect();
    world.nodes.obey(Inbound::SendNodeInstances);
    let mut times = Vec::new();
    for second in 0..1000 {
        for sent in world.take() {
            assert_eq!(sent, Sent::Create(LOCAL));
            times.push(second);
        }
        world.pass_time(1000);
    }
    let pauses: Vec<_> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert_eq!(pauses.len(), 5, "{times:?}");
    for (pause, wanted) in pauses.iter().zip([10, 60, 120, 240, 480]) {
        assert!((wanted..wanted + 3).contains(pause), "{pauses:?}");
    }
    assert_eq!(crate::pass::pause_after(u32::MAX).as_secs(), 3600);

    // a new connection begins again
    world.disconnect();
    world.connect();
    world.pass_time(12_000);
    assert!(!world.take().is_empty());
    world.registered(LOCAL, id(1));
    world.pass_time(7_200_000);
    assert!(!world.take().contains(&Sent::Create(LOCAL)));
}

#[test]
fn a_node_whose_data_comes_late_gets_online() {
    let world = World::known(claim(1));
    let guid = Uuid::from_u128(2);
    world.hooks.empty.lock().insert(guid);
    let child = world.child(2);
    child.node_id.store(Some(Arc::new(id(2))));
    world.pass_time(60_000);
    assert_eq!(world.states(), [state(id(2), false)], "said once");
    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(2000);
    assert!(world.states().contains(&state(id(2), false)));
    world.hooks.empty.lock().remove(&guid);
    world.pass_time(6000);
    assert_eq!(world.states(), [state(id(2), true)]);
    world.pass_time(60_000);
    assert_eq!(world.states(), []);
}

#[test]
fn a_restart_keeps_the_node_ids() {
    let world = World::new(Some(claim(1)), true);
    world.local.node_id.store(Some(Arc::new(id(1))));
    // loaded once more
    world.nodes.claim_id_changed(Some(claim(1)));
    assert_eq!(*world.daemon.writes.lock(), []);
    let archived = world
        .hosts
        .define_archived_host(
            &spec(&Uuid::from_u128(7).to_string(), "old"),
            nd_model::Labels::default(),
            900,
            900,
        )
        .unwrap();
    archived.node_id.store(Some(Arc::new(id(7))));

    world.connect();
    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(1000);
    let mut states = world.states();
    states.sort_by_key(|sent| format!("{sent:?}"));
    assert_eq!(states.len(), 2);
    assert!(states.contains(&state(id(7), false)));
    world.pass_time(60_000);
    let about_archived =
        |sent: &Sent| matches!(sent, Sent::Info { id: node, .. } if *node == id(7));
    assert!(!world.take().iter().any(about_archived));
}

#[test]
fn a_child_comes_replicates_goes_and_returns() {
    let world = World::known(claim(1));
    world.hooks.replicating.lock().insert(Uuid::from_u128(2));
    let child = world.child(2);
    world.pass_time(1000);
    assert_eq!(world.states(), [Sent::Create(child.machine_guid)]);

    world.registered(child.machine_guid, id(2));
    assert_eq!(*world.daemon.told.lock(), [child.machine_guid]);
    world.pass_time(20_000);
    assert_eq!(world.take(), [], "it replicates");
    // Cloud asks, and must not wait
    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(1000);
    assert!(world.states().contains(&state(id(2), false)));

    world.hooks.replicating.lock().clear();
    world.pass_time(12_000);
    let sent = world.take();
    assert!(sent.contains(&state(id(2), true)), "{sent:?}");
    assert!(
        sent.iter()
            .any(|s| matches!(s, Sent::Info { child: true, version, .. }
        if version == "v2-of-child"))
    );
    world.pass_time(60_000);
    world.take();

    // it restarts, and Cloud does not hear of it
    world.leave(&child, 25_000);
    world.pass_time(10_000);
    assert_eq!(world.take(), []);
    let child = world.child(2);
    world.pass_time(500);
    assert_eq!(world.states(), [state(id(2), true)]);
    world.pass_time(60_000);
    let offline = state(id(2), false);
    assert!(!world.take().contains(&offline));

    // it goes for good
    world.leave(&child, 25_000);
    world.pass_time(24_000);
    assert!(world.states().is_empty());
    world.pass_time(2000);
    assert_eq!(world.states(), [offline]);
}

#[test]
fn labels_of_a_child_that_left_still_go_out() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    world.leave(&child, 0);
    child.change_labels(|labels| labels.set("rack", "7", LabelSource::CONFIG));
    world.pass_time(2000);
    let has_label = |sent: &Sent| matches!(sent, Sent::Info { labels, .. } if labels.contains(&("rack".into(), "7".into())));
    assert!(world.take().iter().any(has_label));
    // made ephemeral by the user, much later
    child.last_disconnected.store(1, SeqCst);
    child.set_ephemeral(true);
    world.nodes.host_changed_by_user(&child);
    world.pass_time(2000);
    let is_ephemeral = |sent: &Sent| {
        matches!(sent, Sent::Info { labels, .. }
            if labels.contains(&("_is_ephemeral".into(), "true".into())))
    };
    assert!(world.take().iter().any(is_ephemeral));
}

#[test]
fn a_removed_node_is_forgotten_there_and_here() {
    let gone = |number| Sent::State {
        id: id(number),
        live: false,
        queryable: false,
        functions: false,
    };
    let world = World::known(claim(1));
    let [one, two, three] = [2, 3, 4].map(|number| world.known_child(number));
    for child in [&one, &two, &three] {
        world.leave(child, 0);
    }
    world.pass_time(60_000);
    world.take();

    world.remove(&one);
    assert_eq!(world.take(), [gone(2)]);
    assert_eq!(
        world.daemon.writes.lock().last(),
        Some(&Write::UnregisterNode(one.machine_guid))
    );
    assert!(!world.nodes.board.lock().has(&one.machine_guid));

    // unregistered, but its data stays: Cloud asks, and does not get it back
    assert!(world.nodes.unregister(&two));
    assert!(!world.nodes.unregister(&two));
    assert_eq!(world.take(), [gone(3)]);
    world.nodes.obey(Inbound::SendNodeInstances);
    world.registered(two.machine_guid, id(3));
    world.pass_time(2000);
    assert!(two.node_id.load().is_none());
    assert!(!world.states().contains(&Sent::Create(two.machine_guid)));
    world.child(3);
    world.pass_time(1000);
    assert_eq!(world.states(), [Sent::Create(two.machine_guid)]);

    // while there is no connection
    world.disconnect();
    three.set_ephemeral(true);
    world.remove(&three);
    world.pass_time(5000);
    assert_eq!(world.take(), []);
    world.connect();
    world.pass_time(5000);
    assert!(world.take().contains(&gone(4)));
    world.pass_time(60_000);
    assert!(!world.take().contains(&gone(4)));
}

#[test]
fn a_node_cannot_be_removed_while_its_new_id_is_stored() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    child.node_id.store(None);
    world.leave(&child, 0);
    world.pass_time(60_000);
    world.take();

    let refused = Arc::new(Mutex::new(None));
    let (hosts, host, told) = (world.hosts.clone(), child.clone(), refused.clone());
    *world.contexts.on_renamed.lock() = Some(Box::new(move || {
        *told.lock() = Some(hosts.remove_host(&host));
    }));
    world.registered(child.machine_guid, id(2));
    assert_eq!(*refused.lock(), Some(Err(HostError::Busy)));

    // afterwards it goes, and the database hears of that last
    world.remove(&child);
    assert_eq!(
        world.daemon.writes.lock().last(),
        Some(&Write::UnregisterNode(child.machine_guid))
    );
}

#[test]
fn an_id_that_comes_during_the_removal_is_dropped() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    child.node_id.store(None);
    world.leave(&child, 0);
    world.pass_time(60_000);
    world.take();
    world.daemon.writes.lock().clear();

    let (nodes, guid) = (world.nodes.clone(), child.machine_guid);
    *world.hooks.during_removal.lock() = Some(Box::new(move || {
        nodes.obey(Inbound::CreateNodeInstanceResult(
            CreateNodeInstanceResult {
                node_id: id(2).to_string(),
                machine_guid: guid.to_string(),
            },
        ));
    }));
    world.remove(&child);
    assert_eq!(*world.daemon.writes.lock(), []);
    assert!(child.node_id.load().is_none());
}

#[test]
fn a_node_that_is_being_removed_is_not_introduced_again() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    world.leave(&child, 0);
    world.pass_time(60_000);
    world.take();

    let (nodes, millis, host) = (world.nodes.clone(), world.millis.clone(), child.clone());
    *world.hooks.during_removal.lock() = Some(Box::new(move || {
        // something was due for it, and the thread gets to it now
        nodes.tell_state(&host, Duration::ZERO);
        millis.fetch_add(1, SeqCst);
        nodes.look();
    }));
    world.remove(&child);
    world.pass_time(60_000);
    assert!(!world.states().contains(&Sent::Create(child.machine_guid)));
    assert!(!world.nodes.board.lock().has(&child.machine_guid));
}

#[test]
fn an_ephemeral_node_tells_so_before_it_goes() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    world.leave(&child, 0);
    world.pass_time(60_000);
    child.set_ephemeral(true);
    world.take();
    world.remove(&child);
    let sent = world.take();
    assert!(matches!(
        sent[..],
        [
            Sent::Info { .. },
            Sent::State {
                queryable: false,
                ..
            }
        ]
    ));
}

#[test]
fn a_new_claim_introduces_all_nodes_again() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    let other = world.child(3);
    world.pass_time(1000);
    assert!(world.states().contains(&Sent::Create(other.machine_guid)));
    world.daemon.told.lock().clear();

    world.claim(claim(2));
    let writes = world.daemon.writes.lock().clone();
    let claimed = Some(claim(2));
    assert_eq!(
        writes[writes.len() - 2..],
        [
            Write::InvalidateNodeIds {
                host: LOCAL,
                claim_id: claimed
            },
            Write::ClaimId {
                host: LOCAL,
                claim_id: claimed
            }
        ]
    );
    assert_eq!(world.nodes.local_node_id(), None);
    let told: HashSet<_> = world.daemon.told.lock().iter().copied().collect();
    assert_eq!(told, [child.machine_guid, other.machine_guid].into());

    // the answer to a question of the claim before
    world.registered(other.machine_guid, id(3));
    assert!(other.node_id.load().is_none());

    world.connect();
    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(1000);
    let introduced: HashSet<_> = world
        .states()
        .into_iter()
        .map(|sent| match sent {
            Sent::Create(guid) => guid,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        introduced,
        [LOCAL, child.machine_guid, other.machine_guid].into()
    );
    world.registered(child.machine_guid, id(22));
    world.pass_time(5000);
    let sent = world.take();
    assert!(sent.contains(&state(id(22), true)), "{sent:?}");
    assert!(
        sent.iter()
            .any(|s| matches!(s, Sent::Info { id: node, .. } if *node == id(22)))
    );
}

#[test]
fn what_cloud_gets_wrong_changes_nothing() {
    let world = World::known(claim(1));
    let writes = world.daemon.writes.lock().len();
    for (machine_guid, node_id) in [
        ("", ""),
        ("garbage", "garbage"),
        (&*LOCAL.to_string(), "00000000-0000-0000-0000-000000000000"),
        (&*Uuid::from_u128(99).to_string(), &*id(9).to_string()),
    ] {
        world.nodes.obey(Inbound::CreateNodeInstanceResult(
            CreateNodeInstanceResult {
                node_id: node_id.into(),
                machine_guid: machine_guid.into(),
            },
        ));
    }
    assert_eq!(world.daemon.writes.lock().len(), writes);
    assert_eq!(world.nodes.local_node_id(), Some(id(1)));

    world.check(claim(2), id(1), 5);
    world.check(claim(1), id(9), 5);
    world.pass_time(2000);
    assert_eq!(*world.contexts.checks.lock(), []);
}

#[test]
fn contexts_are_checked_and_stopped() {
    let world = World::known(claim(1));
    world.contexts.stops.lock().clear();
    world.check(claim(1), id(1), 4);
    world.check(claim(1), id(1), 5);
    world.pass_time(100);
    assert_eq!(*world.contexts.checks.lock(), [(LOCAL, Some(5))]);
    assert_eq!(world.nodes.contexts_state(), nd_contexts::Cloud::Online);

    world.nodes.send_contexts(&LOCAL, &[], 9);
    world.nodes.send_context_updates(&LOCAL, &[], 10);
    assert_eq!(world.take().len(), 2);

    // Cloud is slow: it gets everything when it reads again
    *world.wire.refuses.lock() = Some(SendError::Busy);
    world.nodes.send_context_updates(&LOCAL, &[], 11);
    world.wire.is_backed_up.store(true, SeqCst);
    world.pass_time(10_000);
    assert_eq!(world.contexts.checks.lock().len(), 1);
    *world.wire.refuses.lock() = None;
    world.wire.is_backed_up.store(false, SeqCst);
    world.pass_time(2000);
    assert_eq!(world.contexts.checks.lock().last(), Some(&(LOCAL, None)));

    // never again when it is too big
    *world.wire.refuses.lock() = Some(SendError::TooBig);
    world.nodes.send_contexts(&LOCAL, &[], 9);
    world.pass_time(5000);
    assert_eq!(world.contexts.checks.lock().len(), 2);
    *world.wire.refuses.lock() = None;

    let stop = StopStreamingContexts {
        claim_id: claim(1).to_string(),
        node_id: id(1).to_string(),
    };
    world.nodes.obey(Inbound::StopStreamingContexts(stop));
    assert!(world.contexts.stops.lock().remove(&LOCAL));

    // a new connection, although nobody saw that the old one was gone
    world.connect();
    world.check(claim(1), id(1), 6);
    assert!(world.contexts.stops.lock().contains(&LOCAL));
    world.pass_time(100);
    assert_eq!(world.contexts.checks.lock().last(), Some(&(LOCAL, Some(6))));

    world.disconnect();
    assert_eq!(world.nodes.contexts_state(), nd_contexts::Cloud::Offline);
}

#[test]
fn alerts_go_to_health() {
    let world = World::known(claim(1));
    let start = || {
        Inbound::StartAlarmStreaming(StartAlarmStreaming {
            node_id: id(1).to_string(),
            version: 3,
            resets: false,
        })
    };
    world.nodes.obey(start());
    let wanted = Request::Stream {
        node: id(1).to_string(),
        version: 3,
    };
    assert_eq!(*world.alerts.0.lock(), [wanted]);
    world.wire.is_limited.store(true, SeqCst);
    world.nodes.obey(start());
    assert_eq!(world.alerts.0.lock().len(), 1);

    let report = &world.nodes.nodes()[0];
    assert_eq!(report.alerts.unwrap().alerts, 2);
    assert!(report.local && !report.receiver_connected);
    let capabilities = world.nodes.capabilities();
    assert!(capabilities.health_enabled && capabilities.ml_enabled && capabilities.ml_capable);
}

#[test]
fn the_license_manager_gets_no_data() {
    let world = World::new(Some(claim(1)), true);
    world.local.node_id.store(Some(Arc::new(id(1))));
    world.wire.is_limited.store(true, SeqCst);
    world.connect();
    world.nodes.obey(Inbound::SendNodeInstances);
    world.check(claim(1), id(1), 4);
    world.pass_time(120_000);
    let sent = world.take();
    assert!(
        matches!(sent[..], [Sent::State { live: true, .. }]),
        "{sent:?}"
    );
    assert_eq!(*world.contexts.checks.lock(), []);
}

struct Nobody;

impl Provider for Nobody {
    fn start(&self, _: Invocation, _: Responder) {}
}

#[test]
fn functions_go_out_when_they_changed() {
    let world = World::known(claim(1));
    let functions = Functions::new(Limits::default()).host(());
    world.local.slots.set(SlotId::Functions, functions.clone());
    let register = |name: &str| {
        functions.register(
            Origin::Plugin,
            Definition {
                name: name.as_bytes(),
                help: b"help",
                tags: b"top",
                timeout_s: 10,
                priority: 0,
                version: 1,
                access: Access::ANY,
            },
            Arc::new(Nobody),
        );
        world.nodes.functions_changed(&world.local);
    };
    let manifest = |names: &[&str]| {
        let names = names.iter().map(|name| (*name).into()).collect();
        Sent::Manifest(id(1), names)
    };
    register("one");
    world.pass_time(20_000);
    register("two");
    world.pass_time(9000);
    assert_eq!(world.take(), []);
    world.pass_time(2000);
    assert_eq!(world.take(), [manifest(&["one", "two"])]);
    // the same again
    register("two");
    world.pass_time(60_000);
    assert_eq!(world.take(), []);
    // but a new connection may have lost it
    world.connect();
    world.nodes.functions_changed(&world.local);
    world.pass_time(60_000);
    assert_eq!(world.take(), [manifest(&["one", "two"])]);

    world.wire.has_old_cloud.store(true, SeqCst);
    register("three");
    world.pass_time(60_000);
    assert_eq!(world.take(), []);
}

#[test]
fn collectors_are_named_once() {
    let world = World::known(claim(1));
    for (chart, plugin) in [("a", "z.plugin"), ("b", "p.plugin"), ("c", "p.plugin")] {
        let spec = ChartSpec {
            type_id: "t",
            id: chart,
            name: "",
            title: "Title",
            units: "x",
            family: "f",
            context: "t.x",
            plugin,
            module: "m",
            priority: 77,
            update_every: 1,
            chart_type: nd_base::ChartType::Line,
            obsolete: false,
            hidden: false,
            store_first: false,
        };
        let chart = world.local.define_chart(&spec, 1000).unwrap();
        let dimension = DimensionSpec {
            id: "one",
            ..DimensionSpec::default()
        };
        chart.define_dimension(&dimension, 1000).unwrap();
    }
    world.nodes.host_changed(&world.local);
    world.pass_time(40_000);
    let pair = |plugin: &str| (plugin.to_string(), "m".to_string());
    let wanted = Sent::Collectors(id(1), vec![pair("p.plugin"), pair("z.plugin")]);
    assert!(world.take().contains(&wanted));
}

#[test]
fn a_full_buffer_delays_and_loses_nothing() {
    let world = World::known(claim(1));
    *world.wire.refuses.lock() = Some(SendError::Busy);
    let child = world.child(2);
    child.node_id.store(Some(Arc::new(id(2))));
    world.pass_time(30_000);
    assert_eq!(world.take(), []);
    *world.wire.refuses.lock() = None;
    world.pass_time(2000);
    let sent = world.take();
    assert!(sent.contains(&state(id(2), true)));
    assert!(sent.iter().any(|sent| matches!(sent, Sent::Info { .. })));
}

#[test]
fn the_command_of_the_user_and_the_ping_timeout_send_the_state() {
    let world = World::known(claim(1));
    let answer = world.nodes.update_node_info();
    assert_eq!(answer, "Node info update scheduled for \"here\"");
    world.pass_time(1000);
    assert_eq!(world.states().len(), 1);

    world.disconnect();
    let answer = world.nodes.update_node_info();
    assert_eq!(answer, "Agent is not connected to Netdata Cloud");
    world.connect();
    world.pass_time(5000);
    assert_eq!(world.states(), []);
    world.disconnect();
    world.wire.link.lock().after_ping_timeout = true;
    world.connect();
    world.pass_time(1000);
    assert_eq!(world.states().len(), 1);
}

#[test]
fn a_thousand_nodes() {
    let world = World::known(claim(1));
    let children: Vec<_> = (2..1002).map(|number| world.child(number)).collect();
    for (child, number) in children.iter().zip(2..) {
        child.node_id.store(Some(Arc::new(id(number))));
    }
    let before = std::time::Instant::now();
    world.pass_time(400);
    assert_eq!(world.states().len(), 1000);
    for number in 2..1002 {
        world.check(claim(1), id(number), 5);
    }
    // once a second a part of them, so that not all answer at once
    assert!(world.contexts.checks.lock().len() < 200);
    world.pass_time(30_000);
    assert_eq!(world.contexts.checks.lock().len(), 1000);
    world.take();
    let mut manifests = AtomicUsize::new(0);
    for _ in 0..40 {
        world.pass_time(1000);
        let sent = world.take();
        let now = sent.iter().filter(|s| matches!(s, Sent::Manifest(..)));
        let now = now.count();
        assert!(now <= 40, "{now} manifests in a second");
        *manifests.get_mut() += now;
    }
    world.pass_time(60_000);
    let rest = world.take();
    let rest = rest.iter().filter(|s| matches!(s, Sent::Manifest(..)));
    assert_eq!(*manifests.get_mut() + rest.count(), 1000);
    println!("three minutes of 1000 nodes took {:?}", before.elapsed());
}

#[test]
fn a_claim_changes_the_label_of_the_proxy() {
    let world = World::new(Some(claim(1)), false);
    let label = || {
        let labels = world.local.labels();
        labels.get("_aclk_proxy").map(|value| value.to_string())
    };
    assert_eq!(label().as_deref(), Some("none"));
    world.wire.has_proxy.store(true, SeqCst);
    // the same claim, loaded again
    world.nodes.claim_id_changed(Some(claim(1)));
    assert_eq!(label().as_deref(), Some("HTTP"));
}

struct NoQueries;

impl nd_cloud::QueryExecutor for NoQueries {
    fn execute(&self, _: &[u8], _: &nd_cloud::QueryControl) -> nd_cloud::HttpReply {
        nd_cloud::HttpReply::default()
    }
}

#[test]
fn a_panic_over_one_message_does_not_end_the_thread() {
    let world = World::known(claim(1));
    let directory = tempfile::tempdir().unwrap();
    let config = nd_cloud::Config::new(
        directory.path().join("lib"),
        directory.path().join("etc"),
        LOCAL.to_string(),
        "testhost".into(),
        "v2.1.0".into(),
    );
    let (_cloud, commands) = nd_cloud::Cloud::new(config, world.nodes.clone(), Arc::new(NoQueries));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    world.wire.fails_once.store(true, SeqCst);
    let child = world.child(5);
    let thread = std::thread::spawn({
        let nodes = world.nodes.clone();
        move || nodes.run(runtime.handle(), commands)
    });
    let wanted = Sent::Create(child.machine_guid);
    let started = std::time::Instant::now();
    while !world.wire.sent.lock().contains(&wanted) {
        assert!(!thread.is_finished(), "the thread ended");
        assert!(started.elapsed() < Duration::from_secs(20), "never sent");
        world.millis.fetch_add(1000, SeqCst);
        world.nodes.news.notify_one();
        std::thread::sleep(Duration::from_millis(10));
    }
    world.nodes.stop();
    thread.join().unwrap();
}
