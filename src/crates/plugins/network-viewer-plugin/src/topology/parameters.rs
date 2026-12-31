// SPDX-License-Identifier: GPL-3.0-or-later
//! What the caller can choose. The dashboard makes its selectors of this; [`super::options`] reads what they send.

use serde_json::{Value, json};

pub const ACCEPTED: [&str; 8] = [
    "info",
    "group_by",
    "__topology_mode",
    "mode",
    "sockets",
    "protocols",
    "endpoints",
    "labels",
];

pub fn required() -> Value {
    json!([
        {
            "id": "group_by",
            "name": "Group By",
            "help": "Choose the topology actor grouping level.",
            "unique_view": true,
            "type": "select",
            "options": [
                {"id": "process_name", "name": "Process Name", "defaultSelected": true},
                {"id": "pid", "name": "PID"},
                {"id": "container", "name": "Container Name", "aliases": ["container_name"]},
            ],
        },
        {
            "id": "__topology_mode",
            "name": "Mode",
            "help": "Return an aggregated graph by default, or include lossless socket evidence for detailed correlation.",
            "unique_view": true,
            "type": "select",
            "options": [
                {"id": "aggregated", "name": "Aggregated", "defaultSelected": true},
                {"id": "detailed", "name": "Detailed"},
            ],
        },
        {
            "id": "sockets",
            "name": "Sockets",
            "help": "Select one or more socket directions.",
            "type": "multiselect",
            "value_separator": ",",
            "options": [
                {"id": "listening", "name": "Listening", "defaultSelected": true},
                {"id": "inbound", "name": "Inbound", "defaultSelected": true},
                {"id": "outbound", "name": "Outbound", "defaultSelected": true},
            ],
        },
        {
            "id": "protocols",
            "name": "Protocols",
            "help": "Select one or more socket protocol families.",
            "type": "multiselect",
            "value_separator": ",",
            "options": [
                {"id": "ipv4_tcp", "name": "IPv4 TCP", "aliases": ["ipv4-tcp"], "defaultSelected": true},
                {"id": "ipv6_tcp", "name": "IPv6 TCP", "aliases": ["ipv6-tcp"], "defaultSelected": true},
                {"id": "ipv4_udp", "name": "IPv4 UDP", "aliases": ["ipv4-udp"], "defaultSelected": true},
                {"id": "ipv6_udp", "name": "IPv6 UDP", "aliases": ["ipv6-udp"], "defaultSelected": true},
            ],
        },
        {
            "id": "endpoints",
            "name": "Endpoints",
            "help": "Keep non-private endpoints by IP until AS grouping is available.",
            "unique_view": true,
            "type": "select",
            "options": [
                {"id": "by_ip", "name": "Non-Private Endpoints by IP", "aliases": ["by-ip"], "defaultSelected": true},
            ],
        },
        {
            "id": "labels",
            "name": "Labels",
            "help": "Pipe-separated label-key whitelist for optional actor labels. Omit to hide free-form labels.",
            "type": "text",
        },
    ])
}
