// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdata-streaming`: a row for each node, how its data come here and go on. C: `function_netdata_streaming()`.

use std::net::SocketAddr;

use nd_base::Seconds;
use nd_model::IngestType;
use nd_stream_proto::handshake::HandshakeReason;
use nd_system_info::STREAMING_COLUMNS;
use nd_text::fields::{
    FieldFilter, FieldOptions, FieldSummary, FieldTransform, FieldType, FieldVisual,
    finalize_with_expiry, table_begin,
};
use nd_text::{JsonOptions, JsonWriter};

use crate::nodes::{Node, Outbound};
use crate::table::{Cell, Column, Max, default_charts, strings, write};
use crate::{Introspection, Stop, Stopped};

pub(crate) const HELP: &str = "Shows real-time streaming connections and replication status between parent and child \
                               nodes, including connection health, data flow metrics, and ML status.";

const UPDATE_EVERY: i64 = 10;

struct Row<'a> {
    node: &'a Node,
    now: Seconds,
}

/// Milliseconds, which the dashboard takes for dates. Zero stays zero.
fn millis(seconds: Seconds) -> u64 {
    u64::try_from(seconds).unwrap_or(0).saturating_mul(1000)
}

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// The time something is so, and how long.
fn since(at: Seconds) -> Cell {
    match at {
        0 => Cell::Null,
        at => Cell::Uint(millis(at)),
    }
}
fn age(at: Seconds, now: Seconds) -> Cell {
    match at {
        0 => Cell::Null,
        at => Cell::Int(now.saturating_sub(at)),
    }
}

fn ip(address: Option<SocketAddr>) -> Cell {
    Cell::text(address.map_or_else(String::new, |a| a.ip().to_string()))
}
/// An address of the stream to the parent, which says so when there is a stream but no connection.
fn sent_to(outbound: &Outbound, address: Option<SocketAddr>) -> Cell {
    if address.is_none() && outbound.status != "disabled" {
        Cell::text("not connected")
    } else {
        ip(address)
    }
}
fn port(address: Option<SocketAddr>) -> Cell {
    Cell::Uint(address.map_or(0, |a| a.port().into()))
}
fn secured(tls: bool) -> Cell {
    Cell::text(if tls { "SSL" } else { "PLAIN" })
}

fn columns<'a>() -> Vec<Column<Row<'a>>> {
    let mut all: Vec<Column<Row<'a>>> = vec![
        Column::text("Node", "Node's Hostname", |r: &Row<'a>| {
            Cell::text(&*r.node.info.hostname)
        })
        .options(FieldOptions {
            visible: true,
            unique_key: true,
            sticky: true,
            ..FieldOptions::default()
        }),
        Column::new(
            "rowOptions",
            "rowOptions",
            FieldType::None,
            |r: &Row<'a>| Cell::Severity(r.node.severity()),
        )
        .visual(FieldVisual::RowOptions)
        .fixed()
        .options(FieldOptions {
            dummy: true,
            ..FieldOptions::default()
        }),
        Column::text(
            "Ephemerality",
            "The type of ephemerality for the node",
            |r: &Row<'a>| {
                Cell::text(if r.node.info.ephemeral {
                    "ephemeral"
                } else {
                    "permanent"
                })
            },
        )
        .visible(),
        Column::text(
            "AgentName",
            "The name of the Netdata agent",
            |r: &Row<'a>| Cell::text(&*r.node.info.program_name),
        ),
        Column::text(
            "AgentVersion",
            "The version of the Netdata agent",
            |r: &Row<'a>| Cell::text(&*r.node.info.program_version),
        ),
    ];

    all.extend(STREAMING_COLUMNS.iter().map(|system| {
        let field = system.field;
        let column = Column::text(system.key, system.name, move |r: &Row<'a>| {
            Cell::text(r.node.info.system.get(field).unwrap_or(""))
        });
        match system.group_by {
            Some(_) => column,
            None => column.filter(FieldFilter::None),
        }
    }));

    all.extend([
        Column::time("dbFrom", "DB Data Retention From", |r: &Row<'a>| {
            Cell::Uint(millis(r.node.status.first_time))
        })
        .summary(FieldSummary::Min),
        Column::time("dbTo", "DB Data Retention To", |r: &Row<'a>| {
            Cell::Uint(millis(r.node.status.last_time))
        }),
        Column::duration("dbDuration", "DB Data Retention Duration", |r: &Row<'a>| {
            let (first, last) = (r.node.status.first_time, r.node.status.last_time);
            if first != 0 && last > first {
                Cell::Uint(unsigned(last - first))
            } else {
                Cell::Null
            }
        })
        .visible(),
        Column::number(
            "dbMetrics",
            "Time-series Metrics in the DB",
            |r: &Row<'a>| Cell::Uint(r.node.status.data.metrics),
        )
        .visible(),
        Column::number("dbInstances", "Instances in the DB", |r: &Row<'a>| {
            Cell::Uint(r.node.status.data.instances)
        })
        .visible(),
        Column::number("dbContexts", "Contexts in the DB", |r: &Row<'a>| {
            Cell::Uint(r.node.status.data.contexts)
        })
        .visible(),
        Column::text(
            "InStatus",
            "Data Collection Online Status",
            |r: &Row<'a>| Cell::text(r.node.status.ingest.name()),
        )
        .visible(),
        Column::text("OutStatus", "Streaming Online Status", |r: &Row<'a>| {
            Cell::text(r.node.outbound.status)
        })
        .visible(),
        Column::text("MlStatus", "ML Status", |r: &Row<'a>| {
            Cell::text(r.node.ml_status())
        })
        .visible(),
    ]);
    all.extend(inbound_columns());
    all.extend(outbound_columns());
    all.extend(ml_columns());
    all.extend([
        Column::text("MachineGUID", "Machine GUID", |r: &Row<'a>| {
            Cell::text(&*r.node.host.machine_guid_text)
        }),
        Column::text("NodeID", "Cloud Node ID", |r: &Row<'a>| {
            r.node
                .node_id()
                .map_or(Cell::Null, |id| Cell::text(id.to_string()))
        }),
        // C has no such column. It is the last one, so that the others keep their places.
        Column::number(
            "InRefused",
            "Samples of this child that were refused",
            |r: &Row<'a>| r.node.inbound.refused.map_or(Cell::Null, Cell::Uint),
        )
        .units("samples"),
    ]);
    all
}

fn inbound_columns<'a>() -> Vec<Column<Row<'a>>> {
    vec![
        Column::number(
            "InConnections",
            "Number of times this child connected",
            |r: &Row<'a>| Cell::Uint(r.node.inbound.connections.into()),
        )
        .transform(FieldTransform::None),
        Column::time(
            "InSince",
            "Last Data Collection Status Change",
            |r: &Row<'a>| since(r.node.status.since),
        )
        .descending()
        .summary(FieldSummary::Min),
        Column::duration(
            "InAge",
            "Last Data Collection Online Status Change Age",
            |r: &Row<'a>| age(r.node.status.since, r.now),
        )
        .filter(FieldFilter::Range)
        .visible(),
        Column::text(
            "InReason",
            "Data Collection Online Status Reason",
            |r: &Row<'a>| {
                Cell::text(match r.node.status.ingest_type {
                    IngestType::Localhost => "LOCALHOST",
                    IngestType::Virtual => "VIRTUAL NODE",
                    IngestType::Child | IngestType::Archived => {
                        HandshakeReason::shown(r.node.inbound.reason)
                    }
                })
            },
        )
        .visible(),
        Column::number(
            "InHops",
            "Data Collection Distance Hops from Origin Node",
            |r: &Row<'a>| Cell::Int(r.node.status.hops.into()),
        )
        .transform(FieldTransform::None)
        .ascending()
        .summary(FieldSummary::Min)
        .visible(),
        Column::percent(
            "InReplCompletion",
            "Inbound Replication Completion",
            1,
            |r: &Row<'a>| Cell::Double(r.node.inbound.completion),
        )
        .summary(FieldSummary::Min)
        .visible(),
        Column::number(
            "InReplInstances",
            "Inbound Replicating Instances",
            |r: &Row<'a>| Cell::Uint(r.node.inbound.replicating.into()),
        )
        .units("instances"),
        Column::text("InLocalIP", "Inbound Local IP", |r: &Row<'a>| {
            if r.node.is_collected_here() {
                Cell::text("localhost")
            } else {
                ip(r.node.inbound.peers.local)
            }
        }),
        Column::number("InLocalPort", "Inbound Local Port", |r: &Row<'a>| {
            port(r.node.inbound.peers.local)
        })
        .ascending()
        .summary(FieldSummary::Count),
        Column::text("InRemoteIP", "Inbound Remote IP", |r: &Row<'a>| {
            ip(r.node.inbound.peers.remote)
        }),
        Column::number("InRemotePort", "Inbound Remote Port", |r: &Row<'a>| {
            port(r.node.inbound.peers.remote)
        })
        .ascending()
        .summary(FieldSummary::Count),
        Column::text("InSSL", "Inbound SSL Connection", |r: &Row<'a>| {
            secured(r.node.inbound.tls)
        }),
        Column::new(
            "InCapabilities",
            "Inbound Connection Capabilities",
            FieldType::Array,
            |r: &Row<'a>| Cell::List(r.node.inbound.capabilities.names().collect()),
        )
        .visual(FieldVisual::Pill)
        .filter(FieldFilter::Multiselect),
        Column::number(
            "CollectedMetrics",
            "Time-series Metrics Currently Collected",
            |r: &Row<'a>| Cell::Uint(r.node.status.data.collected_metrics),
        )
        .max(Max::Of("dbMetrics"))
        .visible(),
        Column::number(
            "CollectedInstances",
            "Instances Currently Collected",
            |r: &Row<'a>| Cell::Uint(r.node.status.data.collected_instances),
        )
        .max(Max::Of("dbInstances"))
        .visible(),
        Column::number(
            "CollectedContexts",
            "Contexts Currently Collected",
            |r: &Row<'a>| Cell::Uint(r.node.status.data.collected_contexts),
        )
        .max(Max::Of("dbContexts"))
        .visible(),
    ]
}

fn outbound_columns<'a>() -> Vec<Column<Row<'a>>> {
    let traffic = |key, name, at: usize| {
        Column::number(key, name, move |r: &Row<'a>| {
            Cell::Uint(r.node.outbound.traffic.get(at).copied().unwrap_or(0))
        })
        .units("bytes")
    };
    vec![
        Column::number(
            "OutConnections",
            "Number of times connected to a parent",
            |r: &Row<'a>| Cell::Uint(r.node.outbound.connections.into()),
        )
        .transform(FieldTransform::None),
        Column::time("OutSince", "Last Streaming Status Change", |r: &Row<'a>| {
            since(r.node.outbound.since)
        })
        .descending(),
        Column::duration(
            "OutAge",
            "Last Streaming Status Change Age",
            |r: &Row<'a>| age(r.node.outbound.since, r.now),
        )
        .summary(FieldSummary::Min)
        .filter(FieldFilter::Range)
        .visible(),
        Column::text("OutReason", "Streaming Status Reason", |r: &Row<'a>| {
            Cell::text(HandshakeReason::shown(r.node.outbound.reason))
        })
        .visible(),
        Column::number(
            "OutHops",
            "Streaming Distance Hops from Origin Node",
            |r: &Row<'a>| Cell::Int(r.node.outbound.hops.into()),
        )
        .transform(FieldTransform::None)
        .ascending()
        .summary(FieldSummary::Min)
        .visible(),
        Column::percent(
            "OutReplCompletion",
            "Outbound Replication Completion",
            1,
            |r: &Row<'a>| Cell::Double(r.node.outbound.completion),
        )
        .summary(FieldSummary::Min)
        .visible(),
        Column::number(
            "OutReplInstances",
            "Outbound Replicating Instances",
            |r: &Row<'a>| Cell::Uint(r.node.outbound.replicating.into()),
        )
        .units("instances"),
        Column::text("OutLocalIP", "Outbound Local IP", |r: &Row<'a>| {
            sent_to(&r.node.outbound, r.node.outbound.peers.local)
        }),
        Column::number("OutLocalPort", "Outbound Local Port", |r: &Row<'a>| {
            port(r.node.outbound.peers.local)
        })
        .ascending()
        .summary(FieldSummary::Count)
        .filter(FieldFilter::None)
        .max(Max::No),
        Column::text("OutRemoteIP", "Outbound Remote IP", |r: &Row<'a>| {
            sent_to(&r.node.outbound, r.node.outbound.peers.remote)
        }),
        Column::number("OutRemotePort", "Outbound Remote Port", |r: &Row<'a>| {
            port(r.node.outbound.peers.remote)
        })
        .ascending()
        .summary(FieldSummary::Count),
        Column::text("OutSSL", "Outbound SSL Connection", |r: &Row<'a>| {
            secured(r.node.outbound.tls)
        }),
        Column::text(
            "OutCompression",
            "Outbound Compressed Connection",
            |r: &Row<'a>| {
                Cell::text(if r.node.outbound.compression {
                    "COMPRESSED"
                } else {
                    "UNCOMPRESSED"
                })
            },
        ),
        Column::new(
            "OutCapabilities",
            "Outbound Connection Capabilities",
            FieldType::Array,
            |r: &Row<'a>| Cell::List(r.node.outbound.capabilities.names().collect()),
        )
        .visual(FieldVisual::Pill)
        .filter(FieldFilter::Multiselect),
        traffic("OutTrafficData", "Outbound Metric Data Traffic", 0),
        traffic("OutTrafficMetadata", "Outbound Metric Metadata Traffic", 1),
        traffic(
            "OutTrafficReplication",
            "Outbound Metric Replication Traffic",
            2,
        ),
        traffic(
            "OutTrafficFunctions",
            "Outbound Metric Functions Traffic",
            3,
        ),
        Column::new(
            "OutAttemptHandshake",
            "Outbound Connection Attempt Handshake Status",
            FieldType::Array,
            |r: &Row<'a>| Cell::List(r.node.outbound.attempts.clone()),
        )
        .visual(FieldVisual::Pill)
        .filter(FieldFilter::Multiselect),
        Column::time(
            "OutAttemptSince",
            "Last Outbound Connection Attempt Status Change Time",
            |r: &Row<'a>| {
                let at = r.node.outbound.last_attempt;
                at.map_or(Cell::Null, |at| Cell::Uint(at / 1000))
            },
        )
        .descending(),
        Column::duration(
            "OutAttemptAge",
            "Last Outbound Connection Attempt Status Change Age",
            |r: &Row<'a>| {
                let at = r.node.outbound.last_attempt;
                let at = at.and_then(|at| Seconds::try_from(at / 1_000_000).ok());
                at.map_or(Cell::Null, |at| Cell::Int(r.now.saturating_sub(at)))
            },
        )
        .summary(FieldSummary::Min)
        .filter(FieldFilter::Range)
        .visible(),
    ]
}

fn ml_columns<'a>() -> Vec<Column<Row<'a>>> {
    type Of = fn(&crate::MlMetrics) -> u64;
    let ml: [(&str, &str, Of); 5] = [
        ("MlAnomalous", "Number of Anomalous Metrics", |m| {
            m.anomalous
        }),
        ("MlNormal", "Number of Not Anomalous Metrics", |m| m.normal),
        ("MlTrained", "Number of Trained Metrics", |m| m.trained),
        ("MlPending", "Number of Pending Metrics", |m| m.pending),
        ("MlSilenced", "Number of Silenced Metrics", |m| m.silenced),
    ];
    ml.into_iter()
        .map(|(key, name, of)| {
            Column::number(key, name, move |r: &Row<'a>| {
                let running = r.node.ml.filter(|_| r.node.ml_status() == "online");
                running.map_or(Cell::Null, |m| Cell::Uint(of(&m)))
            })
            .units("metrics")
        })
        .collect()
}

fn group_by(json: &mut JsonWriter) {
    let system = STREAMING_COLUMNS
        .iter()
        .filter_map(|c| c.group_by.map(|name| (c.key, name)));
    let others = [
        ("InStatus", "Collection Status"),
        ("OutStatus", "Streaming Status"),
        ("MlStatus", "ML Status"),
        ("InRemoteIP", "Inbound IP"),
        ("OutRemoteIP", "Outbound IP"),
    ];
    json.member_add_object("group_by");
    for (key, name) in system.chain(others) {
        json.member_add_object(key);
        json.member_add_string("name", name);
        strings(json, "columns", &[key]);
        json.object_close();
    }
    json.object_close();
}

pub(crate) fn answer(agent: &Introspection, now: u64, stop: Stop<'_>) -> Result<Vec<u8>, Stopped> {
    let now = Seconds::try_from(now / 1_000_000).unwrap_or(Seconds::MAX);
    let nodes = agent.nodes(now, false, stop)?;
    let rows: Vec<Row<'_>> = nodes.iter().map(|node| Row { node, now }).collect();

    let hostname = agent.hosts.localhost().map(|h| h.info().hostname.clone());
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    table_begin(&mut json, hostname.as_deref(), UPDATE_EVERY, HELP);
    write(&mut json, &columns(), &rows, stop)?;
    json.member_add_string("default_sort_column", "Node");

    json.member_add_object("charts");
    for (column, name) in [
        ("InAge", "Data Collection Age"),
        ("OutAge", "Streaming Age"),
        ("dbDuration", "Retention Duration"),
    ] {
        json.member_add_object(column);
        json.member_add_string("name", name);
        json.member_add_string("type", "stacked-bar");
        strings(&mut json, "columns", &[column]);
        json.object_close();
    }
    json.object_close();
    default_charts(&mut json, &[&["InAge", "Node"], &["OutAge", "Node"]]);
    group_by(&mut json);
    Ok(finalize_with_expiry(json, now.saturating_add(UPDATE_EVERY)))
}
