// SPDX-License-Identifier: GPL-3.0-or-later
//! Children and parents: the states of all nodes, the traffic of each child, and why connections ended.

use std::{collections::HashMap, convert::Infallible};

use nd_base::{ChartType, Seconds};
use nd_collect::{ChartDef, Cx, Device, Devices, Dim, Instance, Table, Value, dim};
use nd_model::{Host, HostFlags, Hosts, Replicating};
use nd_stream_proto::handshake::HandshakeReason;

use crate::table::{Tables, counter, netdata, number};

/// What streaming knows and the model does not. All answers must come without waiting for collection.
pub trait Streaming {
    /// Children may stream to this daemon (`stream.conf` has API keys that are enabled).
    fn is_parent(&self) -> bool;
    /// This daemon streams to a parent.
    fn is_child(&self) -> bool;
    /// What was received for a host: `nd_streaming::receive::Receivers::status`. None when no child ever sent it.
    fn child(&self, host: &Host) -> Option<Child>;
    /// What is sent of a host: `nd_streaming::send::Sender::status`. None when it never was sent.
    fn parent(&self, host: &Host) -> Option<ParentLink>;
    /// How often children asked to stream, and how often they were refused or left, by reason.
    fn inbound_endings(&self) -> (u64, Vec<(HandshakeReason, u64)>);
    /// The same of the attempts and connections to parents.
    fn outbound_endings(&self) -> Vec<(HandshakeReason, u64)>;
}

/// A child as this daemon received from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Child {
    /// Since the daemon started.
    pub bytes_in: u64,
    pub bytes_out: u64,
    /// Since the daemon started.
    pub refused: Refused,
    /// None while it is not connected.
    pub session: Option<ChildSession>,
}

/// Samples of a child that did not go into their charts, by reason: `nd_ingest::Refused`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Refused {
    pub invalid_time: u64,
    pub clock_back: u64,
    pub chart_removed: u64,
    pub collection_ended: u64,
    pub dimension_gone: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChildSession {
    /// Both sides agreed to replicate history.
    pub replicates: bool,
    pub replicating: Replicating,
}

/// The connection of a host to a parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParentLink {
    /// None for a host that is not to be sent.
    pub state: Option<Outbound>,
    /// Connections so far.
    pub connections: u64,
    pub bytes_sent: u64,
}

/// `nd_streaming::send::State`, without `Disabled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outbound {
    Connecting,
    Pending,
    Offline,
    Waiting,
    Replicating,
    Running,
    NoDestination,
    Failed,
}

const OUTBOUND: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inbound {
    Local,
    Virtual,
    Loading,
    Archived,
    Offline,
    Waiting,
    ReplicationWait,
    Replicating,
    Running,
}

const INBOUND: usize = 9;

/// Nodes of one kind by their inbound state.
struct Nodes([u64; INBOUND]);

const fn state<const N: usize>(id: &'static str) -> Dim<Nodes> {
    number(id, |n: &Nodes| Value::or_absent(n.0.get(N).copied()))
}

static INBOUND_NODES: [ChartDef<Nodes>; 1] = [netdata(ChartDef {
    // as C, the id has the type twice
    id: "netdata.streaming_inbound_{}",
    context: "netdata.streaming_inbound",
    family: "Streaming",
    title: "Inbound Nodes",
    units: "nodes",
    priority: 130150,
    dims: &[
        state::<{ Inbound::Local as usize }>("local"),
        state::<{ Inbound::Virtual as usize }>("virtual"),
        state::<{ Inbound::Loading as usize }>("loading"),
        state::<{ Inbound::Archived as usize }>("stale archived"),
        state::<{ Inbound::Offline as usize }>("stale disconnected"),
        state::<{ Inbound::Waiting as usize }>("waiting"),
        state::<{ Inbound::ReplicationWait as usize }>("waiting replication"),
        state::<{ Inbound::Replicating as usize }>("replicating"),
        state::<{ Inbound::Running as usize }>("running"),
    ],
    ..ChartDef::LINE
})];

struct Parents([u64; OUTBOUND]);

const fn outbound<const N: usize>(id: &'static str) -> Dim<Parents> {
    number(id, |p: &Parents| Value::or_absent(p.0.get(N).copied()))
}

static OUTBOUND_NODES: [ChartDef<Parents>; 1] = [netdata(ChartDef {
    id: "streaming_outbound",
    family: "Streaming",
    title: "Outbound Nodes",
    units: "nodes",
    priority: 130153,
    dims: &[
        outbound::<{ Outbound::Connecting as usize }>("connecting"),
        outbound::<{ Outbound::Pending as usize }>("pending"),
        outbound::<{ Outbound::Offline as usize }>("offline"),
        outbound::<{ Outbound::Waiting as usize }>("waiting"),
        outbound::<{ Outbound::Replicating as usize }>("replicating"),
        outbound::<{ Outbound::Running as usize }>("running"),
        outbound::<{ Outbound::NoDestination as usize }>("no dst"),
        outbound::<{ Outbound::Failed as usize }>("failed"),
    ],
    ..ChartDef::LINE
})];

/// One child in one call.
struct Sample {
    bytes_in: u64,
    bytes_out: u64,
    state: Inbound,
    connections: u64,
    age: u64,
    refused: Refused,
}

const fn child_chart(
    id: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    kind: ChartType,
    dims: &'static [Dim<Sample>],
) -> ChartDef<Sample> {
    netdata(ChartDef {
        id,
        context,
        family: "Streaming",
        title,
        units,
        priority,
        kind,
        dims,
        ..ChartDef::LINE
    })
}

const fn is<const N: usize>(id: &'static str) -> Dim<Sample> {
    number(id, |s: &Sample| Value::from(s.state as usize == N))
}

static CHILD: [ChartDef<Sample>; 5] = [
    child_chart(
        "streaming.in.traffic.{}",
        "netdata.streaming.in.traffic",
        "Inbound Streaming Traffic",
        "bytes/s",
        130160,
        ChartType::Area,
        &[
            counter("in", |s: &Sample| s.bytes_in.into()),
            dim("out")
                .scale(-1, 1)
                .incremental(|s: &Sample| s.bytes_out.into()),
        ],
    ),
    child_chart(
        "streaming.in.state.{}",
        "netdata.streaming.in.state",
        "Inbound Streaming State",
        "state",
        130161,
        ChartType::Line,
        &[
            is::<{ Inbound::Archived as usize }>("archived"),
            is::<{ Inbound::Offline as usize }>("offline"),
            is::<{ Inbound::Waiting as usize }>("waiting"),
            is::<{ Inbound::ReplicationWait as usize }>("waiting replication"),
            is::<{ Inbound::Replicating as usize }>("replicating"),
            is::<{ Inbound::Running as usize }>("running"),
        ],
    ),
    child_chart(
        "streaming.in.reconnects.{}",
        "netdata.streaming.in.reconnects",
        "Inbound Streaming Reconnects",
        "connects/s",
        130162,
        ChartType::Line,
        &[counter("connections", |s: &Sample| s.connections.into())],
    ),
    child_chart(
        "streaming.in.age.{}",
        "netdata.streaming.in.age",
        "Inbound Streaming State Age",
        "seconds",
        130163,
        ChartType::Line,
        &[number("age", |s: &Sample| s.age.into())],
    ),
    // C has no such chart, so only a child that had a sample refused gets it. The counts themselves, not a rate: a chart
    // that begins with the first refusal would show none for it.
    ChartDef {
        when: Some(|s: &Sample| s.refused != Refused::default()),
        ..child_chart(
            "streaming.in.refused.{}",
            "netdata.streaming.in.refused",
            "Inbound Streaming Refused Samples",
            "samples",
            130164,
            ChartType::Line,
            &[
                number("invalid time", |s: &Sample| s.refused.invalid_time.into()),
                number("clock back", |s: &Sample| s.refused.clock_back.into()),
                number("chart removed", |s: &Sample| s.refused.chart_removed.into()),
                number("collection ended", |s: &Sample| {
                    s.refused.collection_ended.into()
                }),
                number("dimension gone", |s: &Sample| {
                    s.refused.dimension_gone.into()
                }),
            ],
        )
    },
];

/// What the labels of a child's charts were made of.
#[derive(PartialEq, Eq)]
struct Described {
    labels: u64,
    hops: i16,
    node_id: Option<[u8; 16]>,
    hostname: String,
}

struct Kid {
    charts: nd_collect::Charts<Sample>,
    described: Option<Described>,
}

impl Device for Kid {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

/// What is remembered of a node between calls.
#[derive(Clone, Copy, Default)]
struct Node {
    state: Option<(Inbound, bool)>,
    /// When the state or the kind of the node changed.
    changed: Seconds,
    /// It ran since it connected: charts that replicate later do not change its state.
    ran: bool,
    bytes_in: u64,
    bytes_out: u64,
    bytes_sent: u64,
    refused: Refused,
}

/// The dimensions of the event charts: one for each reason, then `info`, `connect` and `other`. The first one,
/// [`HandshakeReason::NEVER`], ends nothing, so accepted connections have its place.
const ACCEPTED: usize = 0;
const REASONS: usize = 42;
const INFO: usize = REASONS;
const CONNECT: usize = REASONS + 1;
const OTHER: usize = REASONS + 2;
const DIMENSIONS: usize = REASONS + 3;

struct Events([u64; DIMENSIONS]);

fn reason_name(at: usize) -> String {
    match at {
        ACCEPTED => "connected".to_owned(),
        INFO => "info".to_owned(),
        CONNECT => "connect".to_owned(),
        OTHER => "other".to_owned(),
        _ => {
            let code = i32::try_from(at).map_or(0, |at| -at);
            HandshakeReason(code).name().to_ascii_lowercase()
        }
    }
}

/// A connection that was there ended with these; the others mean that there was none.
fn is_disconnect(reason: HandshakeReason) -> bool {
    matches!(-reason.0, 13..=29 | 40 | 41)
}

impl Events {
    fn add(&mut self, reason: HandshakeReason, count: u64) {
        let at = usize::try_from(reason.0.saturating_neg())
            .ok()
            .filter(|at| *at < REASONS);
        self.add_at(at.unwrap_or(OTHER), count);
    }
    fn add_at(&mut self, at: usize, count: u64) {
        if let Some(slot) = self.0.get_mut(at) {
            *slot += count;
        }
    }
}

struct EventChart {
    id: &'static str,
    context: &'static str,
    title: &'static str,
    label: &'static str,
    priority: i32,
    chart: crate::direct::Direct,
}

impl EventChart {
    fn new(
        id: &'static str,
        context: &'static str,
        title: &'static str,
        label: &'static str,
        priority: i32,
    ) -> Self {
        Self {
            id,
            context,
            title,
            label,
            priority,
            chart: crate::direct::Direct::default(),
        }
    }

    fn update(&mut self, cx: &Cx<'_>, events: &Events) {
        let labels = [nd_collect::Label {
            name: "type".to_owned(),
            value: self.label.to_owned(),
            kubernetes: false,
        }];
        let spec = nd_collect::ChartSpec {
            type_id: "netdata",
            id: self.id,
            name: "",
            context: self.context,
            family: "Streaming",
            title: self.title,
            units: "events/s",
            plugin: "netdata",
            module: "pulse",
            priority: self.priority,
            kind: ChartType::Line,
            update_every: cx.tick.update_every,
            labels: &labels,
        };
        let names: [String; DIMENSIONS] = std::array::from_fn(reason_name);
        let dims = names.iter().zip(events.0).map(|(name, count)| {
            let dim = nd_collect::DimensionSpec {
                id: name,
                name: "",
                algorithm: nd_base::Algorithm::Incremental,
                multiplier: 1,
                divisor: 1,
                hidden: false,
            };
            (dim, i64::try_from(count).unwrap_or(i64::MAX))
        });
        self.chart.update(cx.sink, &spec, dims, || {});
    }
}

pub(crate) struct Charts {
    nodes: [nd_collect::Charts<Nodes>; 2],
    parents: nd_collect::Charts<Parents>,
    child: Table<Sample>,
    kids: Devices<[u8; 16], Kid>,
    known: HashMap<[u8; 16], Node>,
    /// Bytes of streaming since the start, also of hosts that are gone.
    received: u64,
    sent: u64,
    /// Rejections and disconnects of children, then of parents.
    events: [EventChart; 4],
}

impl Charts {
    pub fn new(tables: &Tables) -> Self {
        let inbound = tables.pulse(&INBOUND_NODES);
        let kind = |kind: &str| inbound.charts(Instance::new(kind).label("type", kind));
        let event = EventChart::new;
        let (in_context, out_context) = (
            "netdata.streaming_events_inbound",
            "netdata.streaming_events_outbound",
        );
        let (in_title, out_title) = ("Inbound Streaming Events", "Outbound Streaming Events");
        Self {
            nodes: [kind("permanent"), kind("ephemeral")],
            parents: tables.pulse(&OUTBOUND_NODES).charts(Instance::default()),
            child: tables.pulse(&CHILD),
            kids: Devices::default(),
            known: HashMap::new(),
            received: 0,
            sent: 0,
            events: [
                event(
                    "streaming_rejections_inbound",
                    in_context,
                    in_title,
                    "rejections",
                    130151,
                ),
                event(
                    "streaming_disconnects_inbound",
                    in_context,
                    in_title,
                    "disconnects",
                    130151,
                ),
                event(
                    "streaming_rejections_outbound",
                    out_context,
                    out_title,
                    "rejections",
                    130154,
                ),
                event(
                    "streaming_disconnects_outbound",
                    out_context,
                    out_title,
                    "disconnects",
                    130154,
                ),
            ],
        }
    }

    /// Returns the bytes received and sent by streaming since the start.
    pub fn collect(
        &mut self,
        cx: &Cx<'_>,
        hosts: &Hosts,
        streaming: Option<&dyn Streaming>,
        extended: bool,
    ) -> Option<(u64, u64)> {
        let streaming = streaming?;
        let (is_parent, is_child) = (streaming.is_parent(), streaming.is_child());
        if !is_parent && !is_child {
            return None;
        }
        let now = Seconds::try_from(cx.tick.now / 1_000_000).unwrap_or(Seconds::MAX);
        let mut inbound = [Nodes([0; INBOUND]), Nodes([0; INBOUND])];
        let mut outbound = Parents([0; OUTBOUND]);
        let (mut connected, mut connecting) = (0, 0);
        let mut seen = HashMap::with_capacity(self.known.len());
        let Self {
            child,
            kids,
            known,
            received,
            sent,
            ..
        } = self;

        let Ok(()) = kids.scan(|kids| {
            for host in hosts.all() {
                let key = *host.machine_guid.as_bytes();
                let mut node = known.get(&key).copied().unwrap_or_default();
                let link = streaming.child(&host);
                let state = inbound_state(&host, link.as_ref(), &mut node);
                let info = host.info();
                let kind = (state, info.ephemeral);
                if node.state != Some(kind) {
                    node.state = Some(kind);
                    node.changed = now;
                }
                if let Some(count) = inbound
                    .get_mut(usize::from(info.ephemeral))
                    .and_then(|nodes| nodes.0.get_mut(state as usize))
                {
                    *count += 1;
                }
                let connections =
                    u64::from(host.connections.load(std::sync::atomic::Ordering::Relaxed));
                connected += connections;
                if let Some(link) = link {
                    // a counter that went back started again
                    *received += link
                        .bytes_in
                        .checked_sub(node.bytes_in)
                        .unwrap_or(link.bytes_in);
                    *sent += link
                        .bytes_out
                        .checked_sub(node.bytes_out)
                        .unwrap_or(link.bytes_out);
                    (node.bytes_in, node.bytes_out) = (link.bytes_in, link.bytes_out);
                    node.refused = link.refused;
                }
                if let Some(parent) = streaming.parent(&host) {
                    if let Some(count) = parent
                        .state
                        .and_then(|state| outbound.0.get_mut(state as usize))
                    {
                        *count += 1;
                    }
                    connecting += parent.connections;
                    *sent += parent
                        .bytes_sent
                        .checked_sub(node.bytes_sent)
                        .unwrap_or(parent.bytes_sent);
                    node.bytes_sent = parent.bytes_sent;
                }
                seen.insert(key, node);

                if is_parent && !host.is_localhost {
                    let kid = kids.visit(&key, || Kid {
                        charts: child.charts(Instance::new(host.machine_guid_text.to_string())),
                        described: None,
                    });
                    describe(kid, &host);
                    let sample = Sample {
                        bytes_in: node.bytes_in,
                        bytes_out: node.bytes_out,
                        state,
                        connections,
                        age: u64::try_from(now.saturating_sub(node.changed)).unwrap_or(0),
                        refused: node.refused,
                    };
                    kid.charts.update(cx, &sample);
                }
            }
            Ok::<(), Infallible>(())
        });
        self.known = seen;

        if is_parent {
            for (charts, nodes) in self.nodes.iter_mut().zip(&inbound) {
                charts.update(cx, nodes);
            }
        }
        if is_child {
            self.parents.update(cx, &outbound);
        }
        if extended {
            self.events(
                cx,
                streaming,
                (is_parent, connected),
                (is_child, connecting),
            );
        }
        Some((self.received, self.sent))
    }

    fn events(
        &mut self,
        cx: &Cx<'_>,
        streaming: &dyn Streaming,
        (is_parent, connected): (bool, u64),
        (is_child, connecting): (bool, u64),
    ) {
        let split = |endings: Vec<(HandshakeReason, u64)>| {
            let mut rejections = Events([0; DIMENSIONS]);
            let mut disconnects = Events([0; DIMENSIONS]);
            for (reason, count) in endings {
                let into = if is_disconnect(reason) {
                    &mut disconnects
                } else {
                    &mut rejections
                };
                into.add(reason, count);
            }
            (rejections, disconnects)
        };
        let [in_rejected, in_left, out_rejected, out_left] = &mut self.events;
        if is_parent {
            let (requests, endings) = streaming.inbound_endings();
            let (mut rejections, mut disconnects) = split(endings);
            if let Some(slot) = rejections.0.get_mut(CONNECT) {
                *slot = requests;
            }
            // this chart also has the accepted connections, as `connected`
            disconnects.add_at(ACCEPTED, connected);
            in_rejected.update(cx, &rejections);
            in_left.update(cx, &disconnects);
        }
        if is_child {
            let (mut rejections, disconnects) = split(streaming.outbound_endings());
            if let Some(slot) = rejections.0.get_mut(CONNECT) {
                *slot = connecting;
            }
            out_rejected.update(cx, &rejections);
            out_left.update(cx, &disconnects);
        }
    }
}

fn inbound_state(host: &Host, link: Option<&Child>, node: &mut Node) -> Inbound {
    let flags = host.flags();
    let session = link.and_then(|link| link.session);
    if session.is_none() {
        node.ran = false;
    }
    if flags.contains(HostFlags::PENDING_CONTEXT_LOAD) {
        return Inbound::Loading;
    }
    if host.is_localhost {
        return Inbound::Local;
    }
    if host.is_virtual() {
        return Inbound::Virtual;
    }
    let Some(session) = session.filter(|_| host.is_online()) else {
        let never = host.connections.load(std::sync::atomic::Ordering::Relaxed) == 0;
        return if never {
            Inbound::Archived
        } else {
            Inbound::Offline
        };
    };
    let Replicating { now, started } = session.replicating;
    let state = if node.ran || !session.replicates || (now == 0 && started > 0) {
        Inbound::Running
    } else if now > 0 {
        Inbound::Replicating
    } else {
        Inbound::ReplicationWait
    };
    node.ran = state == Inbound::Running;
    state
}

/// Puts the labels of the child, and who it is, on its charts.
fn describe(kid: &mut Kid, host: &Host) {
    let info = host.info();
    let labels = host.labels();
    let described = Described {
        labels: labels.version(),
        hops: info.system.hops,
        node_id: host.node_id.load().as_deref().map(|id| *id.as_bytes()),
        hostname: info.hostname.to_string(),
    };
    if kid.described.as_ref() == Some(&described) {
        return;
    }
    let guid = host.machine_guid_text.to_string();
    let mut own = vec![
        ("machine_guid", guid.clone()),
        ("hostname", described.hostname.clone()),
        ("hops", described.hops.to_string()),
    ];
    if let Some(id) = host.node_id.load().as_deref() {
        own.push(("node_id", id.to_string()));
    }
    let mut instance = Instance::new(guid);
    // what the child says about who it is does not count
    for label in labels.iter() {
        if !own.iter().any(|(name, _)| *name == &*label.name) {
            instance = instance.label(label.name.to_string(), label.value.to_string());
        }
    }
    for (name, value) in own {
        instance = instance.label(name, value);
    }
    kid.charts.set_instance(instance);
    kid.described = Some(described);
}
