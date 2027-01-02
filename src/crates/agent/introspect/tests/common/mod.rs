// SPDX-License-Identifier: GPL-3.0-or-later
//! A parent with a child, a virtual node and a child that left, over the model, contexts and canned stream statuses.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use nd_base::{Seconds, SnFlags};
use nd_contexts::{Cloud, model as contexts};
use nd_introspect::{Alerts, Facts, Function, Health, Introspection, MlMetrics, Streams};
use nd_model::collect::{Anomalies, Now};
use nd_model::{
    Chart, ChartSpec, Collected, Dimension, DimensionSpec, Hooks, Host, HostData, HostSpec,
    LabelSource, Labels,
};
use nd_model_test::{Contexts, host_spec};
use nd_stream_proto::{Capabilities, handshake::HandshakeReason, path::PathEntry};
use nd_streaming::{receive, send};
use nd_system_info::SystemInfo;
use serde_json::Value;
use uuid::Uuid;

/// Seconds since the epoch of the first sample, and of the question.
pub const THEN: Seconds = 1_700_000_000;
pub const NOW: Seconds = THEN + 100;

pub const PARENT: &str = "11111111-1111-1111-1111-111111111111";
pub const CHILD: &str = "22222222-2222-2222-2222-222222222222";
pub const VNODE: &str = "33333333-3333-3333-3333-333333333333";
pub const GONE: &str = "44444444-4444-4444-4444-444444444444";
/// The agent that the parent sends to; it has no host here.
pub const ABOVE: &str = "55555555-5555-5555-5555-555555555555";

pub fn guid(text: &str) -> Uuid {
    Uuid::parse_str(text).unwrap()
}

/// The hooks of the world, and one thing of its own: which hosts have had their history from a child.
struct Model {
    contexts: Contexts,
    receiving: Arc<Mutex<Vec<Uuid>>>,
}

impl Hooks for Model {
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        self.contexts.known_dimension(chart, id)
    }
    fn host_changed(&self, host: &Arc<Host>) {
        self.contexts.host_changed(host);
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        self.contexts.chart_changed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        self.contexts.dimension_changed(chart, dimension);
    }
    fn host_data(&self, host: &Host) -> HostData {
        let mut data = self.contexts.host_data(host);
        if self.receiving.lock().unwrap().contains(&host.machine_guid) {
            data.receiving = nd_model::Replicating { now: 0, started: 1 };
        }
        data
    }
}

#[derive(Default)]
pub struct Canned {
    pub outbound: HashMap<Uuid, send::Status>,
    pub inbound: HashMap<Uuid, receive::Status>,
    pub path: HashMap<Uuid, Vec<PathEntry>>,
}

impl Streams for Canned {
    fn outbound(&self, host: &Arc<Host>) -> Option<send::Status> {
        self.outbound.get(&host.machine_guid).cloned()
    }
    fn inbound(&self, host: &Arc<Host>) -> Option<receive::Status> {
        self.inbound.get(&host.machine_guid).cloned()
    }
    fn path(&self, host: &Arc<Host>) -> Vec<PathEntry> {
        self.path
            .get(&host.machine_guid)
            .cloned()
            .unwrap_or_default()
    }
}

struct Known;

impl Facts for Known {
    fn started(&self) -> Seconds {
        THEN
    }
    fn health(&self, host: &Arc<Host>) -> Health {
        if host.is_localhost {
            Health::Online(Alerts {
                critical: 1,
                warning: 2,
                clear: 3,
            })
        } else {
            Health::Disabled
        }
    }
    fn ml(&self, _: &Arc<Host>) -> Option<MlMetrics> {
        None
    }
}

pub fn sent(state: send::State, hops: i16) -> send::Status {
    send::Status {
        state,
        since: THEN + 10,
        reason: HandshakeReason::CONNECTED,
        connections: 1,
        hops,
        ends: Some(send::Ends {
            local: "192.0.2.1:40000".parse().unwrap(),
            peer: "192.0.2.2:19999".parse().unwrap(),
        }),
        destination: "parent.invalid".into(),
        tls: false,
        capabilities: Capabilities::ZSTD | Capabilities::PATHS,
        replicating: nd_model::Replicating { now: 0, started: 3 },
        traffic: send::TrafficBytes {
            data: 100,
            metadata: 20,
            functions: 0,
            replication: 3,
        },
        received: 0,
        parents: Vec::new(),
        buffer: (0, 0),
    }
}

fn entry(hostname: &str, id: &str, hops: i16) -> PathEntry {
    PathEntry {
        hostname: hostname.into(),
        host_id: guid(id),
        hops,
        since: THEN + i64::from(hops),
        first_time: THEN,
        ..PathEntry::default()
    }
}

fn add_chart(host: &Arc<Host>, id: &str, context: &str, dimensions: &[&str], seconds: i64) {
    let spec = ChartSpec {
        type_id: "fix",
        id,
        context,
        title: "A title",
        units: "units",
        ..ChartSpec::default()
    };
    let chart = host.define_chart(&spec, THEN).unwrap();
    let dimensions: Vec<_> = dimensions
        .iter()
        .map(|id| {
            let spec = DimensionSpec {
                id,
                ..DimensionSpec::default()
            };
            chart.define_dimension(&spec, THEN).unwrap()
        })
        .collect();
    let clock = Now {
        wall: THEN as u64 * 1_000_000,
        since_boot: 1,
    };
    for end in THEN + 1..=THEN + seconds {
        let mut points = chart
            .begin_points(clock, 1, end, end, Anomalies::Child)
            .unwrap();
        for dimension in &dimensions {
            points
                .store(
                    dimension,
                    Collected::Integer(1),
                    1.0,
                    SnFlags::NOT_ANOMALOUS,
                )
                .unwrap();
        }
        points.finish();
    }
    contexts::collect_stored(&chart, dimensions.iter().map(|d| &**d));
}

pub struct World {
    pub agent: Arc<Introspection>,
}

impl World {
    pub fn new() -> Self {
        Self::with(|_| {})
    }

    pub fn with(change: impl FnOnce(&mut Canned)) -> Self {
        let receiving = Arc::new(Mutex::new(Vec::new()));
        let seen = receiving.clone();
        let world = nd_model_test::World::with(THEN, |contexts| {
            Arc::new(Model {
                contexts,
                receiving: seen,
            })
        });
        let hosts = world.hosts.clone();
        let catalogue = world.contexts.clone();
        let define = |guid: &str, hostname: &str, local: bool, is_virtual: bool| {
            let spec = HostSpec {
                registry_hostname: "",
                system: {
                    let mut system = SystemInfo::default();
                    system.hops = i16::from(!local);
                    Arc::new(system)
                },
                ..host_spec(guid, hostname)
            };
            let host = if local {
                hosts.define_localhost(&spec, THEN).unwrap()
            } else if is_virtual {
                let labels = Labels::default();
                hosts
                    .define_virtual_node(guid, hostname, &labels, THEN)
                    .unwrap()
            } else {
                Arc::clone(&hosts.define_host(&spec, THEN).unwrap())
            };
            host.change_labels(|labels| labels.set("_os_name", "Fixture", LabelSource::AUTO));
            host
        };
        let parent = define(PARENT, "parent", true, false);
        let child = define(CHILD, "child", false, false);
        let vnode = define(VNODE, "vnode", false, true);
        let gone = define(GONE, "gone", false, false);
        let connect = |host: &Arc<Host>| {
            let pin = host.pin().unwrap();
            (pin.attach(THEN).unwrap(), pin)
        };
        let (_, _child_pin) = connect(&child);
        let (left, pin) = connect(&gone);
        add_chart(&parent, "load", "fix.load", &["a", "b", "c"], 100);
        add_chart(&child, "load", "fix.load", &["a", "b"], 100);
        add_chart(&vnode, "virtual", "fix.virtual", &["x"], 100);
        add_chart(&gone, "other", "fix.other", &["a", "b"], 50);
        receiving
            .lock()
            .unwrap()
            .extend([child.machine_guid, vnode.machine_guid]);
        catalogue.tick(NOW - 1, Cloud::Unclaimed);
        while catalogue.work() {}
        // what the daemon does when a child leaves
        gone.detach(left, THEN + 50);
        drop(pin);
        contexts::host(&gone).unwrap().disconnected();
        catalogue.tick(NOW, Cloud::Unclaimed);
        while catalogue.work() {}
        catalogue.tick(NOW + 1, Cloud::Unclaimed);

        let mut canned = Canned::default();
        let at = |id| guid(id);
        for (host, hops) in [(PARENT, 1), (CHILD, 2), (VNODE, 2)] {
            canned
                .outbound
                .insert(at(host), sent(send::State::Running, hops));
        }
        let mut left = sent(send::State::Disabled, 2);
        left.reason = HandshakeReason::RECEIVER_LEFT;
        left.ends = None;
        canned.outbound.insert(at(GONE), left);
        let connected = receive::Connected {
            since: THEN + 5,
            ends: None,
            tls: true,
            capabilities: Capabilities::PATHS,
            replicating: nd_model::Replicating { now: 0, started: 1 },
            replication_requests: 1,
            replication_answers: 1,
        };
        for (host, connection, reason) in [
            (CHILD, Some(connected.clone()), None),
            (VNODE, Some(connected), None),
            (GONE, None, Some(HandshakeReason::CLOSED_BY_REMOTE)),
        ] {
            let mut status = receive::Status {
                connection,
                reason,
                bytes_in: 0,
                bytes_out: 0,
                refused: Default::default(),
            };
            if host == CHILD {
                status.refused.invalid_time = 4;
                status.refused.clock_back = 3;
            }
            canned.inbound.insert(at(host), status);
        }
        let us = entry("parent", PARENT, 1);
        let above = entry("above", ABOVE, 2);
        canned
            .path
            .insert(at(PARENT), vec![entry("parent", PARENT, 0), above.clone()]);
        canned.path.insert(
            at(CHILD),
            vec![entry("child", CHILD, 0), us.clone(), above.clone()],
        );
        change(&mut canned);

        let agent = Arc::new(Introspection {
            hosts,
            contexts: catalogue,
            streams: Arc::new(canned),
            facts: Arc::new(Known),
        });
        Self { agent }
    }

    pub fn ask(&self, function: Function, command: &str) -> Value {
        let now = NOW as u64 * 1_000_000;
        let body = self.agent.answer(function, command, now, &|| false);
        serde_json::from_slice(&body.ok().unwrap()).unwrap()
    }
}
