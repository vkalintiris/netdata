// SPDX-License-Identifier: GPL-3.0-or-later
//! The JSON of the answer. `src/plugins.d/FUNCTION_TOPOLOGY_SCHEMA.json` describes it.

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{
    activity::Activity,
    columns,
    compact::{Column, Table},
    graph::{CgroupRow, Connections, Correlation, Evidence, Graph, Port, ProcessRow},
    labels::Label,
    options::{Grouping, Mode, Options},
    parameters, types,
};
use crate::host::Host;

/// Seconds until the graph is asked for again.
pub const EVERY: u32 = 5;

/// Around the graph, and all that there is when only the description of the Function is asked for.
#[derive(Serialize)]
pub struct Envelope<'a> {
    status: u16,
    #[serde(rename = "type")]
    kind: &'static str,
    v: u32,
    update_every: u32,
    has_history: bool,
    help: &'static str,
    accepted_params: [&'static str; 8],
    required_params: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Data<'a>>,
    expires: u64,
}

impl<'a> Envelope<'a> {
    pub fn new(data: Option<Data<'a>>) -> Self {
        Self {
            status: 200,
            kind: "topology",
            v: 3,
            update_every: EVERY,
            has_history: false,
            help: super::HELP,
            accepted_params: parameters::ACCEPTED,
            required_params: parameters::required(),
            data,
            expires: crate::functions::now() + u64::from(EVERY),
        }
    }
}

#[derive(Serialize)]
pub struct Data<'a> {
    schema_version: &'static str,
    producer: Value,
    collected_at: String,
    view: Value,
    dictionaries: Value,
    types: Value,
    presentation: Value,
    correlation: Correlations<'a>,
    actors: Table<'a, super::graph::Actor<'a>>,
    links: Table<'a, super::graph::Link>,
    tables: Tables<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<EvidenceTables<'a>>,
    stats: Value,
}

#[derive(Serialize)]
struct Correlations<'a> {
    rules: Value,
    points: Table<'a, Correlation>,
    claims: Table<'a, Correlation>,
}

/// A table with its type.
#[derive(Serialize)]
#[serde(bound(serialize = ""))]
struct Typed<'a, R> {
    #[serde(rename = "type")]
    kind: &'static str,
    table: Table<'a, R>,
}

#[derive(Serialize)]
struct Tables<'a> {
    actor: ActorTables<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relationship: Option<LinkTables<'a>>,
}

#[derive(Serialize)]
struct ActorTables<'a> {
    socket_ports: Typed<'a, Port>,
    processes: Typed<'a, ProcessRow<'a>>,
    cgroups: Typed<'a, CgroupRow<'a>>,
    actor_labels: Typed<'a, Label>,
}

#[derive(Serialize)]
struct LinkTables<'a> {
    connections: Typed<'a, Connections>,
}

#[derive(Serialize)]
struct EvidenceTables<'a> {
    socket: Typed<'a, Evidence<'a>>,
}

impl<'a> Data<'a> {
    /// `at` is when the sockets were read, in microseconds since the epoch.
    pub fn new(
        graph: &'a Graph<'a>,
        activity: &Activity,
        host: &Host,
        options: &Options,
        at: u64,
    ) -> Self {
        let correlated = |rows| Table {
            columns: columns::correlations(),
            rows,
        };
        Self {
            schema_version: "netdata.topology.v1",
            producer: producer(host),
            collected_at: nd_text::datetime::rfc3339(at, 6, true),
            view: json!({
                "id": "network-connections",
                "scope": options.grouping.id(),
                "mode": options.mode.id(),
                "supported_modes": [Mode::Aggregated.id(), Mode::Detailed.id()],
                "group_by": [Grouping::Name.id(), Grouping::Pid.id(), Grouping::Container.id()],
            }),
            // each table has its own
            dictionaries: json!({"strings": []}),
            types: types::registry(options.grouping, options.mode, &graph.label_keys),
            presentation: types::presentation(),
            correlation: Correlations {
                rules: types::correlation_rules(),
                points: correlated(&graph.points),
                claims: correlated(&graph.claims),
            },
            actors: Table {
                columns: columns::actors(),
                rows: &graph.actors,
            },
            links: Table {
                columns: columns::links(),
                rows: &graph.links,
            },
            tables: Tables {
                actor: ActorTables {
                    socket_ports: typed("socket_ports", columns::ports(), &graph.ports),
                    processes: typed("processes", columns::processes(), &graph.processes),
                    cgroups: typed("cgroups", columns::cgroups(), &graph.cgroups),
                    actor_labels: typed("actor_labels", columns::labels(), &graph.labels),
                },
                relationship: (!graph.connections.is_empty()).then(|| LinkTables {
                    connections: typed("connections", columns::connections(), &graph.connections),
                }),
            },
            evidence: (options.mode == Mode::Detailed).then(|| EvidenceTables {
                socket: typed("socket", columns::evidence(), &graph.evidence),
            }),
            stats: stats(graph, activity, options),
        }
    }
}

fn typed<'a, R>(kind: &'static str, columns: Vec<Column<R>>, rows: &'a [R]) -> Typed<'a, R> {
    Typed {
        kind,
        table: Table { columns, rows },
    }
}

fn producer(host: &Host) -> Value {
    let mut producer = Map::new();
    producer.insert("source".into(), "network-connections".into());
    producer.insert("instance".into(), host.node().into());
    if !host.machine_guid.is_empty() {
        producer.insert("machine_guid".into(), host.machine_guid.as_str().into());
    }
    producer.insert("plugin".into(), "network-viewer.plugin".into());
    producer.insert("capabilities".into(), json!(["topology-v1"]));
    producer.into()
}

fn stats(graph: &Graph<'_>, activity: &Activity, options: &Options) -> Value {
    let (directions, protocols) = (options.directions, options.protocols);
    json!({
        "group_by": options.grouping.id(),
        "mode": options.mode.id(),
        "sockets_listening": directions.listening,
        "sockets_inbound": directions.inbound,
        "sockets_outbound": directions.outbound,
        "endpoints_mode_selected": "by_ip",
        "endpoints_mode_effective": "by_ip",
        "protocol_ipv4_tcp": protocols.ipv4_tcp,
        "protocol_ipv6_tcp": protocols.ipv6_tcp,
        "protocol_ipv4_udp": protocols.ipv4_udp,
        "protocol_ipv6_udp": protocols.ipv6_udp,
        "sockets_total": activity.sockets,
        "sockets_without_remote_endpoint": activity.skipped,
        "actors": graph.actors.len(),
        "local_process_actors": activity.instances.len(),
        "endpoint_actors": activity.peers.len(),
        "links": graph.links.len(),
        "socket_evidence_rows": graph.evidence.len(),
        "socket_port_rows": graph.ports.len(),
        "process_rows": graph.processes.len(),
        "cgroup_rows": graph.cgroups.len(),
        "correlation_points": graph.points.len(),
        "correlation_claims": graph.claims.len(),
        "ownership_links": activity.instances.len(),
    })
}
