// SPDX-License-Identifier: GPL-3.0-or-later
//! What the dashboard shows when a person opens an actor: a few labels, and sections made of tables of the graph.

use serde_json::{Value, json};

use super::options::Mode;
use crate::system;

/// A column of a section that shows a column of the table as it is.
pub fn direct(id: &str, label: &str, column: &str, cell: &str) -> Value {
    json!({
        "id": id,
        "label": label,
        "projection": {"kind": "direct", "column": column},
        "cell": cell,
    })
}

/// A column that is only there when the section is opened wide.
pub fn expanded(mut column: Value) -> Value {
    if let Some(column) = column.as_object_mut() {
        column.insert("visibility".into(), "expanded".into());
    }
    column
}

/// The actor on the other side of a link.
fn opposite_actor(label: &str) -> Value {
    json!({
        "id": "actor",
        "label": label,
        "projection": {
            "kind": "opposite_actor",
            "src_actor_column": "src_actor",
            "dst_actor_column": "dst_actor",
        },
        "cell": "actor_link",
    })
}

/// The labels at the top. `fields` are keys of labels with the names to show.
pub fn modal(fields: &[(&str, &str)], hides_ownership: bool, sections: &[Value]) -> Value {
    let fields: Vec<Value> = fields
        .iter()
        .map(|(key, label)| json!({"key": key, "label": label, "max_values": 5}))
        .collect();
    let excluded: &[&str] = match hides_ownership {
        true => &["ownership"],
        false => &[],
    };
    json!({
        "labels": {
            "table": "actor_labels",
            "identification": {"enabled": true, "fields": fields},
        },
        "mini_topology": {"depth": 1, "exclude_link_types": excluded},
        "sections": sections,
    })
}

/// The actors that belong to this host.
pub fn owned_actors() -> Value {
    json!({
        "id": "actors",
        "label": "Actors",
        "order": 1,
        "source": {"kind": "links"},
        "owner_filter": {
            "mode": "incident_link",
            "src_actor_column": "src_actor",
            "dst_actor_column": "dst_actor",
        },
        "row_filters": [{"column": "type", "op": "eq", "value": "ownership"}],
        "columns": [
            opposite_actor("Actor"),
            direct("sockets", "Sockets", "socket_count", "number"),
            expanded(direct("evidence", "Evidence", "evidence_count", "number")),
        ],
    })
}

fn of_actor(id: &str, label: &str, order: u32, columns: &[Value]) -> Value {
    json!({
        "id": id,
        "label": label,
        "order": order,
        "source": {"kind": "actor_table", "table": id},
        "owner_filter": {"mode": "actor_column", "actor_column": "actor"},
        "columns": columns,
    })
}

pub fn processes(order: u32) -> Value {
    let columns = [
        direct("pid", "PID", "pid", "number"),
        direct("process", "Process", "process", "text"),
        direct("user", "User", "username", "text"),
        direct("namespace", "Namespace", "namespace_type", "badge"),
        direct("local_ip", "Local IP", "local_ip", "text"),
        expanded(direct("cmdline", "Command", "cmdline", "text")),
    ];
    of_actor("processes", "Processes", order, &columns)
}

pub fn cgroups(order: u32) -> Value {
    let columns = [
        direct("pid", "PID", "pid", "number"),
        direct("status", "Status", "cgroup_status", "badge"),
        direct("orchestrator", "Orchestrator", "orchestrator", "badge"),
        direct("kind", "Kind", "actor_kind", "badge"),
        direct("container", "Container", "container_name", "text"),
        direct("systemd_unit", "Systemd Unit", "systemd_unit_name", "text"),
        direct("systemd_kind", "Systemd Kind", "systemd_unit_kind", "badge"),
        expanded(direct("cgroup_name", "Cgroup", "cgroup_name", "text")),
        expanded(direct("cgroup_path", "Cgroup Path", "cgroup_path", "text")),
    ];
    of_actor("cgroups", "CGroups", order, &columns)
}

/// What the actor needs and who needs it: its connections as a client, and as a server. `order` is that of the first.
pub fn connections(mode: Mode, order: u32) -> [Value; 2] {
    [
        side(
            mode,
            order,
            "Dependencies",
            "src_actor",
            "Service",
            ["Server", "server"],
        ),
        side(
            mode,
            order + 1,
            "Dependants",
            "dst_actor",
            "Client",
            ["Client", "client"],
        ),
    ]
}

/// `own` is the column that has the actor itself, `opposite` what the actor of the other side is called, and `address` the
/// name of its address and the columns that have it.
fn side(
    mode: Mode,
    order: u32,
    label: &str,
    own: &str,
    opposite: &str,
    [address, columns]: [&str; 2],
) -> Value {
    let id = match (own, mode) {
        ("src_actor", Mode::Aggregated) => "dependencies",
        ("src_actor", Mode::Detailed) => "dependency_sockets",
        (_, Mode::Aggregated) => "dependants",
        (_, Mode::Detailed) => "dependant_sockets",
    };
    let ip = format!("{columns}_ip");
    // one row stands for many ports when it is aggregated
    let (source, endpoint) = match mode {
        Mode::Aggregated => (
            json!({"kind": "relationship_table", "table": "connections"}),
            json!({"kind": "formatted_endpoint", "ip_column": ip, "protocol_column": "protocol"}),
        ),
        Mode::Detailed => (
            json!({"kind": "evidence", "evidence": "socket"}),
            json!({
                "kind": "formatted_endpoint",
                "ip_column": ip,
                "port_column": format!("{columns}_port"),
                "protocol_column": "protocol",
            }),
        ),
    };
    let mut shown = vec![
        opposite_actor(opposite),
        json!({"id": "endpoint", "label": address, "projection": endpoint, "cell": "endpoint"}),
        direct("protocol", "Protocol", "protocol", "badge"),
        direct("state", "State", "state", "badge"),
        direct("sockets", "Sockets", "socket_count", "number"),
    ];
    if system::TCP_MEASURED {
        shown.extend([
            expanded(direct(
                "retransmissions",
                "Retransmissions",
                "retransmissions",
                "number",
            )),
            direct("rtt", "RTT max", "rtt_ms_max", "number"),
            expanded(direct(
                "recv_rtt",
                "Receiver RTT max",
                "recv_rtt_ms_max",
                "number",
            )),
        ]);
    }
    json!({
        "id": id,
        "label": label,
        "order": order,
        "source": source,
        "owner_filter": {"mode": "actor_column", "actor_column": own},
        "columns": shown,
    })
}
