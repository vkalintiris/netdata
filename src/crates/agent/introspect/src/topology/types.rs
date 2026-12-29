// SPDX-License-Identifier: GPL-3.0-or-later
//! What the dashboard is told about the kinds of actors, links and tables, and how to present them.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::graph::Graph;
use super::tables::{EVIDENCE, definitions};

/// The kinds of actors: id and label. The legend shows the label without "Netdata".
const ACTORS: [(&str, &str); 4] = [
    ("parent", "Parent"),
    ("child", "Child"),
    ("vnode", "Virtual Node"),
    ("stale", "Stale Node"),
];

/// The kinds of links: id, label and the label of a port.
const LINKS: [(&str, &str, &str); 3] = [
    ("streaming", "Streaming", "Streaming child"),
    ("virtual", "Virtual origin", "Virtual node"),
    ("stale", "Stale data", "Stale node"),
];

/// The names of the host labels of the actors of one kind.
fn label_keys<'a>(graph: &'a Graph, kind: &str) -> BTreeSet<&'a str> {
    graph
        .labels
        .iter()
        .filter(|l| l.kind == "host_label")
        .filter(|l| graph.actors.get(l.actor).is_some_and(|a| a.kind == kind))
        .map(|l| l.key.as_str())
        .collect()
}

fn identification(kind: &str) -> Value {
    let vnode: &[(&str, &str)] = &[
        ("hostname", "Hostname"),
        ("type", "Node Type"),
        ("_vnode_type", "Vnode Type"),
        ("vendor", "Vendor"),
        ("model", "Model"),
        ("address", "Address"),
        ("location", "Location"),
        ("sys_object_id", "Sys Object ID"),
        ("lldp_loc_sys_name", "LLDP Name"),
        ("health_status", "Health"),
        ("stream_status", "Stream"),
        ("ingest_status", "Ingest"),
        ("agent_version", "Agent"),
    ];
    let parent: &[(&str, &str)] = &[
        ("retained_node_count", "Retained Nodes"),
        ("child_count", "Direct Children"),
    ];
    let first: &[(&str, &str)] = &[
        ("hostname", "Hostname"),
        ("type", "Node Type"),
        ("health_status", "Health"),
        ("stream_status", "Stream"),
        ("ingest_status", "Ingest"),
    ];
    let rest: &[(&str, &str)] = &[
        ("os_name", "OS"),
        ("_os_version", "OS Version"),
        ("_kernel_version", "Kernel"),
        ("architecture", "Architecture"),
        ("_system_cpu_model", "CPU"),
        ("_system_cores", "Cores"),
        ("_system_ram_total", "RAM"),
        ("_virtualization", "Virtualization"),
        ("_container", "Container"),
        ("_cloud_provider_type", "Cloud"),
        ("_cloud_instance_type", "Instance"),
        ("_cloud_instance_region", "Region"),
        ("agent_version", "Agent"),
    ];
    let fields: Vec<_> = match kind {
        "vnode" => vnode.to_vec(),
        "parent" => [first, parent, rest].concat(),
        _ => [first, rest].concat(),
    };
    let fields: Vec<Value> = fields
        .into_iter()
        .map(|(key, label)| json!({ "key": key, "label": label, "max_values": 1 }))
        .collect();
    json!({ "enabled": true, "fields": fields })
}

/// A column of a table of a modal that shows a column of the data.
fn direct(column: &str, label: &str, cell: &str) -> Value {
    json!({
        "id": column, "label": label,
        "projection": { "kind": "direct", "column": column },
        "cell": cell,
    })
}

/// A column that links to the actor of a reference.
fn link_to(id: &str, label: &str, actor_column: &str) -> Value {
    json!({
        "id": id, "label": label,
        "projection": { "kind": "actor_ref_label", "actor_column": actor_column },
        "cell": "actor_link",
    })
}

/// A column that shows the kind of the actor of a reference.
fn kind_of(id: &str, actor_column: &str) -> Value {
    json!({
        "id": id, "label": "Node type",
        "projection": { "kind": "label_lookup", "actor_column": actor_column, "label_key": "type" },
        "cell": "badge",
    })
}

fn section(
    order: u64,
    id: &str,
    label: &str,
    table: &str,
    owner: &str,
    columns: Vec<Value>,
    empty: &str,
) -> Map<String, Value> {
    let mut all = Map::new();
    all.insert("id".into(), id.into());
    all.insert("label".into(), label.into());
    all.insert("order".into(), order.into());
    all.insert(
        "source".into(),
        json!({ "kind": "actor_table", "table": table }),
    );
    all.insert(
        "owner_filter".into(),
        json!({ "mode": "actor_column", "actor_column": owner }),
    );
    all.insert("columns".into(), columns.into());
    all.insert("empty_label".into(), empty.into());
    all
}

fn sections() -> Vec<Value> {
    let mut path = section(
        1,
        "stream_path",
        "Stream path",
        "stream_path",
        "actor",
        vec![
            direct("path_index", "Hop", "number"),
            link_to("path_actor", "Node", "path_actor"),
            direct("hostname", "Hostname", "text"),
            direct("hops", "Hops", "number"),
            direct("since", "Since", "timestamp"),
            direct("first_time", "First seen", "timestamp"),
        ],
        "No stream path rows",
    );
    path.insert(
        "sort".into(),
        json!({ "column": "path_index", "direction": "asc" }),
    );
    let mut retained = section(
        2,
        "retained_nodes",
        "Retained nodes",
        "retention",
        "observer_actor",
        vec![
            link_to("actor", "Node", "actor"),
            kind_of("actor_type", "actor"),
            direct("db_status", "Status", "badge"),
            direct("db_from", "From", "timestamp"),
            direct("db_to", "To", "timestamp"),
            direct("db_duration", "Duration", "duration"),
            direct("db_metrics", "Metrics", "number"),
            direct("db_instances", "Instances", "number"),
            direct("db_contexts", "Contexts", "number"),
        ],
        "No retained nodes",
    );
    retained.insert(
        "sort".into(),
        json!({ "column": "db_duration", "direction": "desc" }),
    );
    let inbound = section(
        3,
        "inbound",
        "Received nodes",
        "inbound",
        "parent_actor",
        vec![
            link_to("child", "Node", "child_actor"),
            link_to("source", "Received from", "source_actor"),
            kind_of("child_type", "child_actor"),
            direct("received_type", "Received as", "badge"),
            direct("ingest_status", "Ingest", "badge"),
            direct("hops", "Hops", "number"),
            direct("collected_metrics", "Metrics", "number"),
            direct("collected_instances", "Instances", "number"),
            direct("collected_contexts", "Contexts", "number"),
            direct("replication_completion", "Replication %", "number"),
            direct("ingest_age", "Age", "duration"),
            direct("ssl", "TLS", "badge"),
            direct("alerts_critical", "Critical", "number"),
            direct("alerts_warning", "Warning", "number"),
        ],
        "No received nodes",
    );
    let outbound = section(
        4,
        "outbound",
        "Outbound streams",
        "outbound",
        "sender_actor",
        vec![
            link_to("node", "Node", "node_actor"),
            kind_of("node_type", "node_actor"),
            link_to("destination", "Destination", "destination_actor"),
            direct("stream_status", "Status", "badge"),
            direct("stream_age", "Age", "duration"),
            direct("hops", "Hops", "number"),
            direct("collected_metrics", "Metrics", "number"),
            direct("collected_instances", "Instances", "number"),
            direct("collected_contexts", "Contexts", "number"),
            direct("replication_completion", "Replication %", "number"),
            direct("ssl", "TLS", "badge"),
            direct("compression", "Compression", "badge"),
        ],
        "No outbound streams",
    );
    [path, retained, inbound, outbound].map(Value::from).into()
}

fn actor_type(graph: &Graph, id: &str, label: &str) -> Value {
    // colour, size, and whether it has ports
    let (color, icon, size, repulsion) = match id {
        "parent" => (
            "primary",
            "parent",
            json!({ "mode": "metric", "metric_column": "retained_node_count", "scale": "emphasized" }),
            "stronger",
        ),
        "child" => (
            "primary",
            "netdata-agent",
            json!({ "mode": "fixed", "scale": "normal" }),
            "normal",
        ),
        "vnode" => (
            "warning",
            "netdata-agent",
            json!({ "mode": "fixed", "scale": "normal" }),
            "normal",
        ),
        _ => (
            "dim",
            "netdata-agent",
            json!({ "mode": "fixed", "scale": "compact" }),
            "weaker",
        ),
    };
    let is_parent = id == "parent";
    let name = if matches!(id, "parent" | "child") {
        format!("Netdata {label}")
    } else {
        label.to_owned()
    };
    let mut ports = json!({ "show_bullets": is_parent });
    if let (true, Some(ports)) = (is_parent, ports.as_object_mut()) {
        ports.insert(
            "sources".into(),
            json!([{
                "source": "links", "actor_column": "dst_actor", "name_column": "port_name",
                "type_column": "type", "default_type": "streaming",
            }]),
        );
    }
    let mut search = json!({
        "columns": ["display_name", "hostname", "machine_guid", "node_id", "agent_name", "agent_version",
                    "os_name", "architecture"],
        "label_keys": label_keys(graph, id),
    });
    if let (true, Some(search)) = (id == "stale", search.as_object_mut()) {
        search.insert("enabled".into(), true.into());
    }
    json!({
        "layer": "streaming",
        "identity": ["id"],
        "merge_identity": ["machine_guid", "node_id"],
        "aggregation_scopes": ["node"],
        "search": search,
        "presentation": {
            "label": name,
            "role": "actor",
            "icon": icon,
            "color_slot": color,
            "opacity": if id == "stale" { "faded" } else { "normal" },
            "border": { "enabled": is_parent },
            "size": size,
            "layout": { "repulsion": repulsion },
            "label_policy": {
                "columns": ["display_name", "hostname"], "fallback": "type_label", "max_length": 80,
                "array": "reject",
            },
            "ports": ports,
            "modal": {
                "enabled": true,
                "labels": { "enabled": true, "table": "actor_labels", "identification": identification(id) },
                "mini_topology": { "enabled": true, "depth": 1 },
                "sections": sections(),
            },
        },
    })
}

fn link_type(id: &str, label: &str) -> Value {
    let (direction, semantic, color, style, width, opacity) = match id {
        "streaming" => (
            "dependency",
            "traffic",
            "primary",
            "solid",
            "thick",
            "normal",
        ),
        "virtual" => (
            "dependency",
            "ownership",
            "warning",
            "dashed",
            "thin",
            "muted",
        ),
        _ => ("observation", "normal", "dim", "dashed", "thin", "faded"),
    };
    json!({
        "orientation": "directed",
        "direction_role": direction,
        "semantic_role": semantic,
        "aggregation": {
            "direction": "preserve",
            "evidence": "append",
            "metrics": {
                "hops": "max", "evidence_count": "sum", "connections": "sum", "replication_instances": "sum",
                "replication_completion": "avg", "collected_metrics": "sum", "collected_instances": "sum",
                "collected_contexts": "sum",
            },
        },
        "evidence_types": [format!("{id}_link")],
        "presentation": {
            "label": label, "color_slot": color, "line_style": style, "width": width, "opacity": opacity,
            "curve": "auto", "arrow": "forward",
        },
    })
}

fn port_type(id: &str, label: &str) -> Value {
    let (color, opacity) = match id {
        "streaming" => ("primary", "normal"),
        "virtual" => ("warning", "normal"),
        _ => ("dim", "faded"),
    };
    json!({ "presentation": { "label": label, "color_slot": color, "opacity": opacity } })
}

fn keyed(entries: impl Iterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(entries.map(|(k, v)| (k.to_owned(), v)).collect())
}

pub(super) fn registry(graph: &Graph) -> Value {
    let columns = definitions();
    let table_type = |role: &str, aggregation: &str, columns: Vec<Value>| json!({ "role": role, "owner": "actor", "aggregation": aggregation, "columns": columns });
    let evidence = EVIDENCE.iter().map(|&(name, kind)| {
        let value = json!({
            "link_type": kind,
            "role": "relationship_evidence",
            "columns": columns.evidence,
            "match_columns": ["src_actor", "dst_actor", "type"],
        });
        (name, value)
    });
    json!({
        "actor_types": keyed(ACTORS.iter().map(|&(id, label)| (id, actor_type(graph, id, label)))),
        "link_types": keyed(LINKS.iter().map(|&(id, label, _)| (id, link_type(id, label)))),
        "port_types": keyed(LINKS.iter().map(|&(id, _, port)| (id, port_type(id, port)))),
        "evidence_types": keyed(evidence),
        "table_types": {
            "actor_labels": table_type("actor_inventory", "set", columns.actor_labels),
            "stream_path": table_type("actor_detail", "append", columns.stream_path),
            "retention": table_type("actor_detail", "append", columns.retention),
            "inbound": table_type("relationship_summary", "append", columns.inbound),
            "outbound": table_type("relationship_summary", "append", columns.outbound),
        },
        "aggregation_scopes": {
            "node": { "columns": ["machine_guid", "node_id"], "evidence_policy": "preserve" },
        },
    })
}

pub(super) fn presentation() -> Value {
    let legend = |kind: &str, label: &str| json!({ "type": kind, "label": label });
    json!({
        "profile_version": "streaming.v1",
        "selection": {
            "actor_click": {
                "mode": "highlight_path", "path_table": "stream_path", "path_owner_column": "actor",
                "path_actor_column": "path_actor", "path_order_column": "path_index",
            },
        },
        "legend": {
            "actors": ACTORS.map(|(id, label)| legend(id, label)),
            "links": LINKS.map(|(id, label, _)| legend(id, label)),
            "ports": LINKS.map(|(id, _, port)| legend(id, port)),
        },
        "port_fields": [{ "key": "type", "label": "Type" }],
    })
}
