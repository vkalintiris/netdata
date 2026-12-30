// SPDX-License-Identifier: GPL-3.0-or-later
//! A parent with a child, a virtual node and a child that left, over the model, contexts and canned stream statuses.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use nd_base::{DbMode, Seconds, SnFlags};
use nd_contexts::{
    Backend, Catalogue, ChartRow, Cloud, ContextRecord, DimensionRow, Identity, Span, Stored,
    Unreadable, model as contexts,
};
use nd_introspect::{Alerts, Facts, Function, Health, Introspection, MlMetrics, Streams};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::collect::{Anomalies, Now};
use nd_model::{
    Backfill, Chart, ChartSpec, Collected, Dimension, DimensionSpec, Hooks, Host, HostData,
    HostSpec, HostTier, Hosts, LabelSource, Labels,
};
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

/// Contexts learn of the model from here, and the model gets their numbers.
#[derive(Default)]
struct Model {
    receiving: Mutex<Vec<Uuid>>,
}

impl Hooks for Model {
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        contexts::known_dimension(chart, id)
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        contexts::chart_changed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        contexts::dimension_changed(chart, dimension);
    }
    fn host_data(&self, host: &Host) -> HostData {
        let mut data = contexts::host_data(host);
        if self.receiving.lock().unwrap().contains(&host.machine_guid) {
            data.receiving = nd_model::Replicating { now: 0, started: 1 };
        }
        data
    }
}

/// A database without rows, whose samples are in one memory engine.
struct Database(Arc<MemTier>);

fn tiers(engine: &Arc<MemTier>) -> Box<[HostTier]> {
    Box::new([HostTier {
        engine: engine.clone(),
        grouping: 1,
    }])
}

impl Backend for Database {
    fn read_contexts(&self, _: &Uuid, _: &mut dyn FnMut(ContextRecord)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_charts(&self, _: &Uuid, _: &mut dyn FnMut(ChartRow<'_>)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_dimensions(
        &self,
        _: &Uuid,
        _: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_labels(&self, _: &Uuid) -> Result<Labels, Unreadable> {
        Ok(Labels::default())
    }
    fn stored(&self, _: &Uuid, metric: &Uuid) -> Option<Stored> {
        contexts::stored(&tiers(&self.0), metric)
    }
    fn forget_samples(&self, _: &Uuid, _: &Uuid) {}
    fn store_context(&self, _: &Uuid, _: &ContextRecord) {}
    fn delete_context(&self, _: &Uuid, _: &str) {}
    fn delete_metric(&self, _: &Uuid) {}
    fn send_updates(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn send_snapshot(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn host_surveyed(&self, _: &Uuid) {}
    fn host_retention_changed(&self, _: &Uuid, _: Option<Span>) {}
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
    for dimension in &dimensions {
        contexts::collect_sample(dimension);
    }
}

pub struct World {
    pub agent: Arc<Introspection>,
}

impl World {
    pub fn new() -> Self {
        Self::with(|_| {})
    }

    pub fn with(change: impl FnOnce(&mut Canned)) -> Self {
        let engine = Arc::new(MemTier::new(MemoryMode::Alloc, 3600, 1));
        let model = Arc::new(Model::default());
        let catalogue: Arc<Catalogue<Chart>> = {
            let database = Box::new(Database(engine.clone()));
            Arc::new(Catalogue::new(Default::default(), database, THEN))
        };
        let settings = nd_model::Settings {
            gap_when_lost: 3,
            backfill: Backfill::New,
            cleanup_obsolete_charts_after: 3600,
            cleanup_orphan_hosts_after: 3600,
            cleanup_ephemeral_hosts_after: 3600,
        };
        let hosts = Hosts::new(settings, model.clone());
        let define = |guid: &str, hostname: &str, local: bool, is_virtual: bool| {
            let spec = HostSpec {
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
                system: {
                    let mut system = SystemInfo::default();
                    system.hops = i16::from(!local);
                    Arc::new(system)
                },
                mode: DbMode::Alloc,
                history: 3600,
                tiers: tiers(&engine),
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
            let identity = Identity {
                hostname: hostname.into(),
                node_id: None,
            };
            contexts::attach_host(
                &host,
                catalogue.add_host(host.machine_guid, identity, false),
            );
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
        model
            .receiving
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
            is_waiting: false,
            ends: None,
            tls: true,
            capabilities: Capabilities::PATHS,
            replicating: nd_model::Replicating { now: 0, started: 1 },
            replication_requests: 1,
            replication_answers: 1,
        };
        for (host, connection, reason) in [
            (CHILD, Some(connected.clone()), HandshakeReason(1)),
            (VNODE, Some(connected), HandshakeReason(1)),
            (GONE, None, HandshakeReason::CLOSED_BY_REMOTE),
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
