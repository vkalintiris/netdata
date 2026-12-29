// SPDX-License-Identifier: GPL-3.0-or-later
//! The columns of each table of the topology, and the tables of a graph.

use serde_json::{Map, Value, json};

use super::columns::{Column, table, text, time};
use super::graph::{Actor, Graph, Inbound, Label, Link, Outbound, PathRow, Retention};
use crate::{Stop, Stopped};

fn actor_columns() -> Vec<Column<Actor>> {
    vec![
        Column::plain("id", "string", Some("identity"), |a: &Actor| text(&a.id)),
        Column::key("type", |a| text(a.kind)),
        Column::key("layer", |_| "streaming".into()),
        Column::identity("machine_guid", |a| text(&a.machine_guid)),
        Column::identity("node_id", |a| text(&a.node_id)),
        Column::text("hostname", |a| text(&a.hostname)),
        Column::text("display_name", |a| text(&a.hostname)),
        Column::text("severity", |a| text(a.severity)),
        Column::text("ephemerality", |a| text(a.ephemerality)),
        Column::text("ingest_status", |a| text(a.ingest_status)),
        Column::text("stream_status", |a| text(a.stream_status)),
        Column::text("ml_status", |a| text(a.ml_status)),
        Column::text("agent_name", |a| text(&a.agent_name)),
        Column::text("agent_version", |a| text(&a.agent_version)),
        Column::text("health_status", |a| text(a.health_status)),
        Column::text("os_name", |a| text(&a.os_name)),
        Column::text("architecture", |a| text(&a.architecture)),
        Column::text("cpu_count", |a| text(&a.cpu_count)),
        Column::metric("child_count", "uint", "sum", |a| a.child_count.into()),
        Column::metric("retained_node_count", "uint", "max", |a| {
            a.retained_node_count.into()
        }),
        Column::metric("health_critical", "uint", "sum", |a| {
            a.alerts.critical.into()
        }),
        Column::metric("health_warning", "uint", "sum", |a| a.alerts.warning.into()),
        Column::metric("health_clear", "uint", "sum", |a| a.alerts.clear.into()),
    ]
}

type Linked<'a> = (usize, &'a Link);

/// The columns that links and their evidence share.
fn link_columns<'a>(of_links: bool) -> Vec<Column<Linked<'a>>> {
    let mut all = vec![
        Column::reference("src_actor", "actor_ref", |l: &Linked<'a>| l.1.src.into()),
        Column::reference("dst_actor", "actor_ref", |l| l.1.dst.into()),
        Column::key("type", |l| text(l.1.kind)),
        Column::text("state", |l| text(l.1.state)),
        Column::text("port_name", |l| text(&l.1.port_name)),
        Column::timestamp("discovered_at", |l| time(l.1.discovered_at)),
        Column::timestamp("last_seen", |l| time(l.1.last_seen)),
        Column::metric("hops", "int", "max", |l| l.1.hops.into()),
    ];
    if of_links {
        all.push(Column::metric("evidence_count", "uint", "sum", |_| {
            1.into()
        }));
    }
    all.extend([
        Column::metric("connections", "uint", "sum", |l: &Linked<'a>| {
            l.1.connections.into()
        }),
        Column::metric("replication_instances", "uint", "sum", |l| {
            l.1.replication_instances.into()
        }),
        Column::metric("replication_completion", "float", "avg", |l| {
            l.1.replication_completion.into()
        }),
        Column::metric("collected_metrics", "uint", "sum", |l| {
            l.1.collected_metrics.into()
        }),
        Column::metric("collected_instances", "uint", "sum", |l| {
            l.1.collected_instances.into()
        }),
        Column::metric("collected_contexts", "uint", "sum", |l| {
            l.1.collected_contexts.into()
        }),
    ]);
    all
}

fn evidence_columns<'a>() -> Vec<Column<Linked<'a>>> {
    let mut all = vec![Column::reference("link", "link_ref", |l: &Linked<'a>| {
        l.0.into()
    })];
    all.extend(link_columns(false));
    all
}

fn label_columns() -> Vec<Column<Label>> {
    vec![
        Column::reference("actor", "actor_ref", |l: &Label| l.actor.into()),
        Column::plain("key", "string", Some("attribute"), |l| text(&l.key)),
        Column::plain("value", "string", Some("attribute"), |l| text(&l.value)),
        Column::text("source", |l| text(l.source)),
        Column::text("kind", |l| text(l.kind)),
        Column::plain("value_index", "uint", Some("attribute"), |_| Value::Null).nullable(),
    ]
}

fn uuid(id: uuid::Uuid) -> Value {
    if id.is_nil() {
        Value::Null
    } else {
        id.to_string().into()
    }
}

fn path_columns() -> Vec<Column<PathRow>> {
    vec![
        Column::reference("actor", "actor_ref", |p: &PathRow| p.actor.into()),
        Column::reference("path_actor", "actor_ref", |p| p.path_actor.into()),
        Column::plain("path_index", "uint", None, |p| p.path_index.into()),
        Column::text("hostname", |p| text(&p.entry.hostname)),
        Column::identity("host_id", |p| uuid(p.entry.host_id)),
        Column::identity("node_id", |p| uuid(p.entry.node_id)),
        Column::text("claim_id", |p| uuid(p.entry.claim_id)),
        Column::metric("hops", "int", "max", |p| p.entry.hops.into()),
        Column::timestamp("since", |p| time(p.since)),
        Column::timestamp("first_time", |p| time(p.first_time)),
        Column::metric("start_time_ms", "uint", "max", |p| {
            p.entry.start_time_ms.into()
        }),
        Column::metric("shutdown_time_ms", "uint", "max", |p| {
            p.entry.shutdown_time_ms.into()
        }),
        Column::plain("capabilities", "uint", Some("attribute"), |p| {
            p.entry.capabilities.bits().into()
        }),
        Column::plain("flags", "uint", Some("attribute"), |p| {
            p.entry.flags.bits().into()
        }),
    ]
}

fn retention_columns() -> Vec<Column<Retention>> {
    vec![
        Column::reference("actor", "actor_ref", |r: &Retention| r.actor.into()),
        Column::reference("observer_actor", "actor_ref", |r| r.observer.into()),
        Column::text("db_status", |r| text(r.status)),
        Column::timestamp("db_from", |r| time(r.from)),
        Column::timestamp("db_to", |r| time(r.to)),
        Column::metric("db_duration", "duration", "max", |r| {
            let whole = if r.from != 0 {
                r.to.saturating_sub(r.from)
            } else {
                0
            };
            (whole / 1_000_000).into()
        }),
        Column::metric("db_metrics", "uint", "sum", |r| r.metrics.into()),
        Column::metric("db_instances", "uint", "sum", |r| r.instances.into()),
        Column::metric("db_contexts", "uint", "sum", |r| r.contexts.into()),
    ]
}

fn optional(actor: Option<usize>) -> Value {
    actor.map_or(Value::Null, Value::from)
}

fn inbound_columns() -> Vec<Column<Inbound>> {
    vec![
        Column::reference("parent_actor", "actor_ref", |i: &Inbound| i.parent.into()),
        Column::reference("child_actor", "actor_ref", |i| i.child.into()),
        Column::reference("source_actor", "actor_ref", |i: &Inbound| {
            optional(i.source)
        })
        .nullable(),
        Column::text("received_type", |i| text(i.received_type)),
        Column::text("ingest_status", |i| text(i.ingest_status)),
        Column::metric("hops", "int", "max", |i| i.hops.into()),
        Column::metric("collected_metrics", "uint", "sum", |i| {
            i.collected[0].into()
        }),
        Column::metric("collected_instances", "uint", "sum", |i| {
            i.collected[1].into()
        }),
        Column::metric("collected_contexts", "uint", "sum", |i| {
            i.collected[2].into()
        }),
        Column::metric("replication_completion", "float", "avg", |i| {
            i.replication_completion.into()
        }),
        Column::metric("ingest_age", "duration", "max", |i| i.ingest_age.into()),
        Column::text("ssl", |i| text(i.ssl)),
        Column::metric("alerts_critical", "uint", "sum", |i| {
            i.alerts.critical.into()
        }),
        Column::metric("alerts_warning", "uint", "sum", |i| i.alerts.warning.into()),
    ]
}

fn outbound_columns() -> Vec<Column<Outbound>> {
    vec![
        Column::reference("sender_actor", "actor_ref", |o: &Outbound| o.sender.into()),
        Column::reference("node_actor", "actor_ref", |o| o.node.into()),
        Column::reference("destination_actor", "actor_ref", |o: &Outbound| {
            o.destination.into()
        })
        .nullable(),
        Column::text("stream_status", |o| text(o.stream_status)),
        Column::metric("stream_age", "duration", "max", |o| o.stream_age.into()),
        Column::metric("hops", "int", "max", |o| o.hops.into()),
        Column::text("ssl", |o| text(o.ssl)),
        Column::text("compression", |o| text(o.compression)),
        Column::metric("collected_metrics", "uint", "sum", |o| {
            o.collected[0].into()
        }),
        Column::metric("collected_instances", "uint", "sum", |o| {
            o.collected[1].into()
        }),
        Column::metric("collected_contexts", "uint", "sum", |o| {
            o.collected[2].into()
        }),
        Column::metric("replication_instances", "uint", "sum", |o| {
            o.replication_instances.into()
        }),
        Column::metric("replication_completion", "float", "avg", |o| {
            o.replication_completion.into()
        }),
    ]
}

pub(super) fn actors(graph: &Graph, stop: Stop<'_>) -> Result<Value, Stopped> {
    table(&actor_columns(), &graph.actors, stop)
}

pub(super) fn links(graph: &Graph, stop: Stop<'_>) -> Result<Value, Stopped> {
    let rows: Vec<_> = graph.links.iter().enumerate().collect();
    table(&link_columns(true), &rows, stop)
}

/// One table for each kind of link: the evidence type and the kind.
pub(super) const EVIDENCE: [(&str, &str); 3] = [
    ("streaming_link", "streaming"),
    ("virtual_link", "virtual"),
    ("stale_link", "stale"),
];

pub(super) fn evidence(graph: &Graph, stop: Stop<'_>) -> Result<Value, Stopped> {
    let mut all = Map::new();
    for (name, kind) in EVIDENCE {
        let rows: Vec<_> = graph
            .links
            .iter()
            .enumerate()
            .filter(|(_, link)| link.kind == kind)
            .collect();
        let found = table(&evidence_columns(), &rows, stop)?;
        all.insert(name.into(), json!({ "type": name, "table": found }));
    }
    Ok(all.into())
}

pub(super) fn details(graph: &Graph, stop: Stop<'_>) -> Result<Value, Stopped> {
    let of = |name: &str, found: Value| json!({ "type": name, "table": found });
    Ok(json!({
        "actor_labels": of("actor_labels", table(&label_columns(), &graph.labels, stop)?),
        "stream_path": of("stream_path", table(&path_columns(), &graph.path, stop)?),
        "retention": of("retention", table(&retention_columns(), &graph.retention, stop)?),
        "inbound": of("inbound", table(&inbound_columns(), &graph.inbound, stop)?),
        "outbound": of("outbound", table(&outbound_columns(), &graph.outbound, stop)?),
    }))
}

/// The column definitions that the type registry repeats.
pub(super) fn definitions() -> Definitions {
    use super::columns::definitions as of;
    Definitions {
        evidence: of(&evidence_columns()),
        actor_labels: of(&label_columns()),
        stream_path: of(&path_columns()),
        retention: of(&retention_columns()),
        inbound: of(&inbound_columns()),
        outbound: of(&outbound_columns()),
    }
}

pub(super) struct Definitions {
    pub evidence: Vec<Value>,
    pub actor_labels: Vec<Value>,
    pub stream_path: Vec<Value>,
    pub retention: Vec<Value>,
    pub inbound: Vec<Value>,
    pub outbound: Vec<Value>,
}
