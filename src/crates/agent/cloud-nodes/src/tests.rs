// SPDX-License-Identifier: GPL-3.0-or-later
//! The life of nodes with a clock that the tests move, and a connection that remembers what it was given.

/// Children that come and go.
mod children;
/// A claim, the ids that Cloud gives, and what it gets wrong.
mod claiming;
/// Contexts, alerts, functions and collectors of a node.
mod contents;
/// Nodes that are removed, and what can happen at the same time.
mod removal;
/// What delays or repeats messages: a full buffer, very many nodes, a panic.
mod sending;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::Duration;

use nd_base::DbMode;
use nd_cloud::proto::{ContextsCheckpoint, CreateNodeInstanceResult};
use nd_cloud::{Agent, AlertSync, Inbound, Link, Outbound, SendError};
use nd_metadata::Write;
use nd_model::{Hooks, Host, HostData, HostSpec, Hosts, Replicating};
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
    nd_base::now_s()
}

/// The node id of a host in these tests.
fn id(number: u128) -> Uuid {
    Uuid::from_u128(0xf000 + number)
}

fn claim(number: u128) -> Uuid {
    Uuid::from_u128(0xc000 + number)
}
