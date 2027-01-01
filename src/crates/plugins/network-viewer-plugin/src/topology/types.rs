// SPDX-License-Identifier: GPL-3.0-or-later
//! The types of everything in the graph, with how the dashboard draws them. The Cloud and the dashboard know nothing of
//! sockets: all that they do with this graph is said here.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{
    columns,
    modal::{self, direct, expanded},
    options::{Grouping, Mode},
};
use crate::{cgroup::FIELDS, system};

/// The types that an actor may have when it is a container, a service or a user, with their names and icons.
const GROUPS: [(&str, &str, &str); 20] = [
    ("process_group", "Process", "process"),
    ("container", "Container", "container"),
    ("user", "User", "user"),
    ("docker_container", "Docker container", "docker"),
    ("k8s_container", "Kubernetes container", "kubernetes"),
    ("podman_container", "Podman container", "podman"),
    ("lxc_container", "LXC container", "lxc"),
    ("nspawn_container", "systemd-nspawn container", "nspawn"),
    ("vm", "Virtual machine", "vm"),
    ("systemd_service", "Systemd service", "systemd"),
    ("systemd_scope", "Systemd scope", "systemd"),
    ("systemd_slice", "Systemd slice", "systemd"),
    ("systemd_socket", "Systemd socket", "systemd"),
    ("systemd_target", "Systemd target", "systemd"),
    ("systemd_timer", "Systemd timer", "systemd"),
    ("systemd_mount", "Systemd mount", "storage"),
    ("systemd_path", "Systemd path", "systemd"),
    ("systemd_swap", "Systemd swap", "storage"),
    ("systemd_device", "Systemd device", "device"),
    ("systemd_unit", "Systemd unit", "systemd"),
];

/// The labels that processes and groups of them can be found by, besides [`FIELDS`].
const LABEL_KEYS: [&str; 10] = [
    "pid",
    "ppid",
    "uid",
    "net_ns_inode",
    "username",
    "cmdline",
    "namespace_type",
    "local_ip",
    "local_address_space",
    "process",
];

fn placement_ids() -> impl Iterator<Item = &'static str> {
    FIELDS.iter().map(|field| field.id)
}

/// The fields of the names of containers, with what to call them.
const CONTAINER_NAMES: [(&str, &str); 7] = [
    ("k8s_pod_name", "K8s Pod"),
    ("k8s_namespace", "K8s Namespace"),
    ("k8s_workload", "K8s Workload"),
    ("docker_container_name", "Docker Container"),
    ("docker_image", "Docker Image"),
    ("systemd_unit_name", "Systemd Unit"),
    ("systemd_unit_kind", "Systemd Kind"),
];

/// `label_keys` are the labels of containers that are in this graph, by the type of the actors.
pub fn registry(
    grouping: Grouping,
    mode: Mode,
    label_keys: &HashMap<&'static str, Vec<String>>,
) -> Value {
    json!({
        "actor_types": actor_types(grouping, mode, label_keys),
        "link_types": link_types(),
        "port_types": {
            "topology": {
                "presentation": {"label": "Socket", "color_slot": "primary", "opacity": "normal"},
            },
        },
        "evidence_types": {
            "socket": {
                "link_type": "socket",
                "role": "relationship_evidence",
                "columns": columns::evidence(),
                "match_columns": ["client_ip", "client_port", "server_ip", "server_port", "protocol"],
            },
        },
        "table_types": table_types(),
        "aggregation_scopes": {
            "node": {"columns": ["machine_guid", "hostname"], "evidence_policy": "preserve"},
            "process_name": {"columns": ["process"], "evidence_policy": "preserve"},
            "pid": {"columns": ["pid", "net_ns_inode"], "evidence_policy": "preserve"},
            "container": {"columns": ["container_name"], "evidence_policy": "preserve"},
        },
    })
}

fn actor_types(
    grouping: Grouping,
    mode: Mode,
    label_keys: &HashMap<&'static str, Vec<String>>,
) -> Map<String, Value> {
    let keys = |kind: &str| -> Vec<&str> {
        let more = label_keys.get(kind).into_iter().flatten();
        let mut keys: Vec<&str> = LABEL_KEYS.into_iter().chain(placement_ids()).collect();
        for key in more {
            if !keys.contains(&key.as_str()) {
                keys.push(key);
            }
        }
        keys
    };
    let mut types = Map::new();
    types.insert("self".into(), this_host());
    types.insert("process".into(), process(grouping, mode, &keys("process")));
    for (kind, label, icon) in GROUPS {
        types.insert(kind.into(), group(kind, label, icon, mode, &keys(kind)));
    }
    types.insert("endpoint".into(), endpoint(mode));
    types
}

/// What differs between the types of actors.
struct ActorType<'a> {
    label: &'a str,
    icon: &'a str,
    role: &'a str,
    color: &'a str,
    /// The columns that make actors of different answers the same.
    merge_identity: &'a [&'a str],
    scopes: &'a [&'a str],
    search: &'a [&'a str],
    label_keys: &'a [&'a str],
    /// The first of these that is there is the name of the actor.
    names: &'a [&'a str],
    size: Value,
    repulsion: &'a str,
    has_ports: bool,
    modal: Value,
}

impl ActorType<'_> {
    fn json(self) -> Value {
        let ports = match self.has_ports {
            false => json!({"show_bullets": false}),
            true => json!({
                "show_bullets": true,
                "sources": [{
                    "source": "actor_table",
                    "table": "socket_ports",
                    "actor_column": "actor",
                    "name_column": "port",
                    "value_column": "socket_count",
                    "default_type": "topology",
                }],
            }),
        };
        json!({
            "layer": "network",
            "identity": ["id"],
            "merge_identity": self.merge_identity,
            "aggregation_scopes": self.scopes,
            "search": {"columns": self.search, "label_keys": self.label_keys},
            "presentation": {
                "label": self.label,
                "role": self.role,
                "icon": self.icon,
                "color_slot": self.color,
                "border": {"enabled": true},
                "size": self.size,
                "layout": {"repulsion": self.repulsion},
                "label_policy": {
                    "columns": self.names,
                    "fallback": "type_label",
                    "max_length": 80,
                    "array": "reject",
                },
                "ports": ports,
                "modal": self.modal,
            },
        })
    }
}

fn this_host() -> Value {
    let fields = [
        ("hostname", "Hostname"),
        ("socket_count", "Sockets"),
        ("local_ip_count", "Local IPs"),
    ];
    ActorType {
        label: "This host",
        icon: "self",
        role: "actor",
        color: "self",
        merge_identity: &["machine_guid", "hostname"],
        scopes: &["node"],
        search: &["display_name", "hostname", "machine_guid"],
        label_keys: &[],
        names: &["display_name", "hostname"],
        size: json!({"mode": "fixed", "scale": "emphasized"}),
        repulsion: "strongest",
        has_ports: false,
        modal: modal::modal(&fields, false, &[modal::owned_actors()]),
    }
    .json()
}

fn endpoint(mode: Mode) -> Value {
    let fields = [
        ("ip", "IP"),
        ("address_space", "Address Space"),
        ("socket_count", "Sockets"),
    ];
    ActorType {
        label: "Correlation endpoint",
        icon: "remote-endpoint",
        role: "endpoint",
        color: "derived",
        merge_identity: &["ip", "address_space"],
        scopes: &[],
        search: &["display_name", "ip", "address_space"],
        label_keys: &[],
        names: &["display_name", "ip"],
        size: json!({"mode": "fixed", "scale": "compact"}),
        repulsion: "weaker",
        has_ports: false,
        modal: modal::modal(&fields, true, &modal::connections(mode, 1)),
    }
    .json()
}

/// The larger, the more sockets.
fn size_by_sockets() -> Value {
    json!({"mode": "metric", "metric_column": "socket_count", "scale": "normal"})
}

fn sections(mode: Mode) -> [Value; 4] {
    let [dependencies, dependants] = modal::connections(mode, 3);
    [
        modal::processes(1),
        modal::cgroups(2),
        dependencies,
        dependants,
    ]
}

fn process(grouping: Grouping, mode: Mode, label_keys: &[&str]) -> Value {
    let mut fields = vec![
        ("process", "Process"),
        ("pid", "PID"),
        ("username", "User"),
        ("namespace_type", "Namespace"),
        ("local_ip", "Local IP"),
        ("container_name", "Container"),
        ("cgroup_status", "Cgroup Status"),
        ("orchestrator", "Orchestrator"),
        ("cgroup_name", "Cgroup"),
        ("cgroup_path", "Cgroup Path"),
    ];
    fields.extend(CONTAINER_NAMES);
    fields.extend([
        ("actor_kind", "Kind"),
        ("cmdline", "Command"),
        ("socket_count", "Sockets"),
    ]);
    let mut search = vec![
        "display_name",
        "machine_guid",
        "hostname",
        "process",
        "username",
        "cmdline",
        "local_ip",
    ];
    search.extend(placement_ids());
    ActorType {
        label: "Process",
        icon: "process",
        role: "actor",
        color: "primary",
        // a PID means nothing without its host, but the same program on many hosts is one
        merge_identity: match grouping {
            Grouping::Pid => &["machine_guid", "pid"],
            Grouping::Name | Grouping::Container => &["process"],
        },
        scopes: &["process_name", "pid"],
        search: &search,
        label_keys,
        names: &["display_name", "process"],
        size: size_by_sockets(),
        repulsion: "normal",
        has_ports: true,
        modal: modal::modal(&fields, true, &sections(mode)),
    }
    .json()
}

fn group(kind: &str, label: &str, icon: &str, mode: Mode, label_keys: &[&str]) -> Value {
    let fields = match kind {
        "user" => vec![
            ("container_name", "User"),
            ("process", "Process"),
            ("pid", "PID"),
            ("uid", "UID"),
            ("cgroup_status", "Cgroup Status"),
            ("systemd_unit_name", "Systemd Unit"),
            ("socket_count", "Sockets"),
        ],
        _ => {
            let mut fields = vec![
                ("container_name", "Container"),
                ("process", "Process"),
                ("pid", "PID"),
                ("cgroup_status", "Cgroup Status"),
                ("orchestrator", "Orchestrator"),
                ("actor_kind", "Kind"),
            ];
            fields.extend(CONTAINER_NAMES);
            fields.push(("socket_count", "Sockets"));
            fields
        }
    };
    let mut search = vec!["display_name", "machine_guid", "hostname", "process"];
    // one container may have processes in several cgroups
    search.extend(placement_ids().filter(|id| !matches!(*id, "cgroup_name" | "cgroup_path")));
    ActorType {
        label,
        icon,
        role: "actor",
        color: "primary",
        merge_identity: &["container_name"],
        scopes: &["container"],
        search: &search,
        label_keys,
        names: &["display_name", "container_name"],
        size: size_by_sockets(),
        repulsion: "normal",
        has_ports: true,
        modal: modal::modal(&fields, true, &sections(mode)),
    }
    .json()
}

fn link_types() -> Value {
    json!({
        "socket": socket_link("Local socket", "gray", "normal", true),
        "endpoint_socket": socket_link("Endpoint connection", "primary", "normal", false),
        // the Cloud makes these, where the graphs of two hosts meet
        "correlated_socket": socket_link("Correlated socket", "primary", "farthest", true),
        "ownership": {
            "orientation": "hierarchical",
            "direction_role": "ownership",
            "semantic_role": "ownership",
            "aggregation": {
                "direction": "preserve",
                "evidence": "count",
                "metrics": {"evidence_count": "sum", "socket_count": "sum"},
            },
            "presentation": {
                "label": "Actor ownership",
                "color_slot": "dim",
                "opacity": "faded",
                "line_style": "dotted",
                "width": "thin",
                "curve": "auto",
                "arrow": "none",
                "layout": {"strength": "normal", "distance": "normal"},
            },
        },
    })
}

/// `is_scaled`: the more sockets, the wider.
fn socket_link(label: &str, color: &str, distance: &str, is_scaled: bool) -> Value {
    let mut presentation = json!({
        "label": label,
        "color_slot": color,
        "line_style": "solid",
        "width": "thin",
        "curve": "auto",
        "arrow": "forward",
        "layout": {"strength": "normal", "distance": distance},
    });
    if let Some(presentation) = presentation.as_object_mut().filter(|_| is_scaled) {
        let variable = json!({
            "channel": "width",
            "scale_key": "sockets",
            "value_column": "socket_count",
            "min": "thin",
            "max": "emphasis",
        });
        presentation.insert("variable".into(), variable);
    }
    let mut metrics = json!({"evidence_count": "sum", "socket_count": "sum"});
    if let Some(metrics) = metrics.as_object_mut().filter(|_| system::TCP_MEASURED) {
        metrics.insert("retransmissions".into(), "sum".into());
        metrics.insert("rtt_ms_max".into(), "max".into());
        metrics.insert("recv_rtt_ms_max".into(), "max".into());
    }
    json!({
        "orientation": "directed",
        "direction_role": "dependency",
        "semantic_role": "traffic",
        "aggregation": {
            "direction": "preserve",
            "evidence": "append",
            "metrics": metrics,
        },
        "evidence_types": ["socket"],
        "presentation": presentation,
    })
}

fn table_types() -> Value {
    json!({
        "socket_ports": {
            "role": "actor_inventory",
            "owner": "actor",
            "aggregation": "sum",
            "columns": columns::ports(),
            "presentation": {
                "label": "Ports",
                "order": 1,
                "columns": [
                    direct("port", "Port", "port", "number"),
                    direct("protocol", "Protocol", "protocol", "badge"),
                    direct("sockets", "Sockets", "socket_count", "number"),
                ],
            },
        },
        "connections": {
            "role": "relationship_summary",
            "owner": "link",
            "aggregation": "merge_metrics",
            "columns": columns::connections(),
        },
        "processes": {
            "role": "actor_detail",
            "owner": "actor",
            "aggregation": "set",
            "columns": columns::processes(),
            "presentation": {
                "label": "Processes",
                "order": 1,
                "columns": [
                    direct("pid", "PID", "pid", "number"),
                    direct("process", "Process", "process", "text"),
                    direct("user", "User", "username", "text"),
                    expanded(direct("cmdline", "Command", "cmdline", "text")),
                ],
            },
        },
        "cgroups": {
            "role": "actor_detail",
            "owner": "actor",
            "aggregation": "set",
            "columns": columns::cgroups(),
            "presentation": {
                "label": "CGroups",
                "order": 2,
                "columns": [
                    direct("pid", "PID", "pid", "number"),
                    direct("status", "Status", "cgroup_status", "badge"),
                    direct("orchestrator", "Orchestrator", "orchestrator", "badge"),
                    direct("kind", "Kind", "actor_kind", "badge"),
                    direct("container", "Container", "container_name", "text"),
                    expanded(direct("cgroup_path", "Cgroup Path", "cgroup_path", "text")),
                ],
            },
        },
        "actor_labels": {
            "role": "actor_inventory",
            "owner": "actor",
            "aggregation": "set",
            "columns": columns::labels(),
            "presentation": {
                "label": "Labels",
                "order": 0,
                "columns": [
                    direct("key", "Label", "key", "text"),
                    direct("value", "Value", "value", "text"),
                    direct("source", "Source", "source", "badge"),
                    direct("kind", "Kind", "kind", "badge"),
                ],
            },
        },
    })
}

/// How the graph as a whole is shown.
pub fn presentation() -> Value {
    json!({
        "profile_version": "network-connections.v1",
        "selection": {"actor_click": {"mode": "highlight_connections"}},
        "legend": {
            "actors": [
                {"type": "self", "label": "This host"},
                {"type": "process", "label": "Process"},
                {"type": "endpoint", "label": "Correlation endpoint"},
            ],
            "links": [
                {"type": "ownership", "label": "Process ownership"},
                {"type": "socket", "label": "Local socket"},
                {"type": "endpoint_socket", "label": "Endpoint connection"},
                {"type": "correlated_socket", "label": "Correlated socket"},
            ],
            "ports": [{"type": "topology", "label": "Socket"}],
        },
        "port_fields": [
            {"key": "type", "label": "Type"},
            {"key": "socket_count", "label": "Sockets"},
        ],
        "scale_keys": {"sockets": {"label": "Sockets", "unit": "count"}},
    })
}

/// How the graphs of several hosts are joined: where a process of one host has the address and port that another host talks
/// to, the process takes the place of the address.
pub fn correlation_rules() -> Value {
    json!({
        columns::RULE: {
            "action": "absorb",
            "class": "resolve_loose_side",
            "priority": 1,
            "key_space": "network_socket",
            "key": [
                {"column": "protocol"},
                {"literal": ":"},
                {"column": "address_space"},
                {"literal": ":"},
                {"column": "ip"},
                {"literal": ":"},
                {"column": "port"},
            ],
            "point_actor_types": ["endpoint"],
            "claim_actor_types": ["process", "container"],
            "correlation_link_types": ["endpoint_socket"],
            "output_link_type": "correlated_socket",
        },
    })
}
