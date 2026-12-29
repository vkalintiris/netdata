// SPDX-License-Identifier: GPL-3.0-or-later
//! `topology:streaming`: the agents and nodes this daemon knows of, and how data move between them, as a
//! `netdata.topology.v1` document. C: `function_streaming_topology()`.

mod columns;
mod graph;
mod tables;
mod types;

use serde_json::{Value, json};

use crate::{Introspection, Stop, Stopped, arguments};

pub(crate) const HELP: &str = "Shows streaming topology relations across Netdata agents, including directional \
                               parent/child links and transport metadata.";

const UPDATE_EVERY: u64 = 10;

/// The members that every answer has.
fn envelope() -> Value {
    json!({
        "status": 200,
        "type": "topology",
        "update_every": UPDATE_EVERY,
        "has_history": false,
        "help": HELP,
        "accepted_params": ["info"],
        "required_params": [],
    })
}

pub(crate) fn answer(
    agent: &Introspection,
    command: &str,
    now: u64,
    stop: Stop<'_>,
) -> Result<Vec<u8>, Stopped> {
    let mut answer = envelope();
    let seconds = now / 1_000_000;
    if let Some(members) = answer.as_object_mut() {
        if !arguments(command).any(|word| word == "info") {
            members.insert("data".into(), data(agent, now, stop)?);
        }
        members.insert("expires".into(), (seconds + UPDATE_EVERY).into());
    }
    Ok(answer.to_string().into_bytes())
}

fn data(agent: &Introspection, now: u64, stop: Stop<'_>) -> Result<Value, Stopped> {
    let seconds = i64::try_from(now / 1_000_000).unwrap_or(i64::MAX);
    let nodes = agent.nodes(seconds, true, stop)?;
    let graph = graph::Graph::build(&nodes, now, agent.facts.started(), stop)?;

    let producer = nodes.iter().find(|n| n.host.is_localhost).map(|local| {
        let mut producer = json!({
            "source": "streaming",
            "instance": local.guid().to_string(),
            "machine_guid": local.guid().to_string(),
            "agent_version": &*local.info.program_version,
            "plugin": "netdata",
            "capabilities": ["topology-v1"],
        });
        if let (Some(id), Some(members)) = (local.node_id(), producer.as_object_mut()) {
            members.insert("node_id".into(), id.to_string().into());
        }
        producer
    });

    Ok(json!({
        "schema_version": "netdata.topology.v1",
        "producer": producer,
        "collected_at": columns::time(now),
        "view": { "id": "streaming", "scope": "node", "mode": "detailed", "group_by": ["node"] },
        "dictionaries": { "strings": [] },
        "types": types::registry(&graph),
        "presentation": types::presentation(),
        "actors": tables::actors(&graph, stop)?,
        "links": tables::links(&graph, stop)?,
        "evidence": tables::evidence(&graph, stop)?,
        "tables": { "actor": tables::details(&graph, stop)? },
        "stats": {
            "actors": graph.actors.len(),
            "links": graph.links.len(),
            "evidence_rows": graph.links.len(),
            "stream_path_rows": graph.path.len(),
            "retention_rows": graph.retention.len(),
            "inbound_rows": graph.inbound.len(),
            "outbound_rows": graph.outbound.len(),
        },
    }))
}
