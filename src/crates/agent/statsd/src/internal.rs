// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts about the server itself, shown when the daemon charts itself.

use std::sync::Arc;

use nd_base::{Algorithm, ChartType};

use crate::chart::{ChartDef, ChartUpdate, DimensionDef};

/// Counters of the network side, all since the start but `tcp_connected`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Network {
    pub tcp_connects: i64,
    pub tcp_disconnects: i64,
    pub tcp_connected: i64,
    pub tcp_reads: i64,
    pub tcp_packets: i64,
    pub tcp_bytes: i64,
    pub udp_reads: i64,
    pub udp_packets: i64,
    pub udp_bytes: i64,
    pub errors: i64,
}

const TYPES: [&str; 7] = [
    "gauges",
    "counters",
    "timers",
    "meters",
    "histograms",
    "sets",
    "dictionaries",
];
const PROTOCOLS: [&str; 2] = ["tcp", "udp"];

struct Spec {
    id: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i64,
    chart_type: ChartType,
    algorithm: Algorithm,
    dimensions: &'static [&'static str],
}

const EVENTS: [&str; 9] = [
    "gauges",
    "counters",
    "timers",
    "meters",
    "histograms",
    "sets",
    "dictionaries",
    "unknown",
    "errors",
];

const fn spec(
    id: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i64,
    algorithm: Algorithm,
    dimensions: &'static [&'static str],
) -> Spec {
    Spec {
        id,
        context: id,
        title,
        units,
        priority,
        chart_type: ChartType::Stacked,
        algorithm,
        dimensions,
    }
}

const SPECS: [Spec; 9] = {
    use Algorithm::{Absolute, Incremental};
    [
        spec(
            "statsd_metrics",
            "Metrics in the netdata statsd database",
            "metrics",
            132010,
            Absolute,
            &TYPES,
        ),
        spec(
            "statsd_useful_metrics",
            "Useful metrics in the netdata statsd database",
            "metrics",
            132010,
            Absolute,
            &TYPES,
        ),
        spec(
            "statsd_events",
            "Events processed by the netdata statsd server",
            "events/s",
            132011,
            Incremental,
            &EVENTS,
        ),
        spec(
            "statsd_reads",
            "Read operations made by the netdata statsd server",
            "reads/s",
            132012,
            Incremental,
            &PROTOCOLS,
        ),
        spec(
            "statsd_bytes",
            "Bytes read by the netdata statsd server",
            "kilobits/s",
            132013,
            Incremental,
            &PROTOCOLS,
        ),
        spec(
            "statsd_packets",
            "Network packets processed by the netdata statsd server",
            "packets/s",
            132014,
            Incremental,
            &PROTOCOLS,
        ),
        Spec {
            context: "statsd_tcp_connects",
            chart_type: ChartType::Line,
            ..spec(
                "tcp_connects",
                "statsd server TCP connects and disconnects",
                "events",
                132015,
                Incremental,
                &["connects", "disconnects"],
            )
        },
        Spec {
            context: "statsd_tcp_connected",
            chart_type: ChartType::Line,
            ..spec(
                "tcp_connected",
                "statsd server TCP connected sockets",
                "sockets",
                132016,
                Absolute,
                &["connected"],
            )
        },
        Spec {
            context: "statsd_private_charts",
            chart_type: ChartType::Area,
            ..spec(
                "private_charts",
                "Private metric charts created by the netdata statsd server",
                "charts",
                132020,
                Absolute,
                &["charts"],
            )
        },
    ]
};

pub(crate) fn definitions(update_every: u32) -> Vec<Arc<ChartDef>> {
    SPECS
        .iter()
        .map(|s| {
            let dimensions = s
                .dimensions
                .iter()
                .map(|&d| {
                    let (multiplier, divisor) = match (s.id, d) {
                        ("statsd_bytes", _) => (8, 1000),
                        (_, "disconnects") => (-1, 1),
                        _ => (1, 1),
                    };
                    DimensionDef::new(d, b"", s.algorithm, multiplier, divisor)
                })
                .collect();
            Arc::new(ChartDef {
                type_id: "netdata".into(),
                id: format!("netdata.{}", s.id),
                name: format!("netdata.{}", s.id),
                family: "statsd".into(),
                context: format!("netdata.{}", s.context),
                title: s.title.into(),
                units: s.units.into(),
                module: "stats".into(),
                priority: s.priority,
                update_every,
                chart_type: s.chart_type,
                hidden: false,
                store_first: false,
                history: None,
                dimensions,
            })
        })
        .collect()
}

/// The values of [`definitions`], in their order. The counts per type are in the order of [`TYPES`].
pub(crate) fn updates(
    charts: &[Arc<ChartDef>],
    metrics: [i64; 7],
    useful: [i64; 7],
    events: [i64; 7],
    unknown: i64,
    private_charts: i64,
    n: Network,
) -> impl Iterator<Item = ChartUpdate> {
    let mut all_events = events.to_vec();
    all_events.extend([unknown, n.errors]);
    let values = [
        metrics.to_vec(),
        useful.to_vec(),
        all_events,
        vec![n.tcp_reads, n.udp_reads],
        vec![n.tcp_bytes, n.udp_bytes],
        vec![n.tcp_packets, n.udp_packets],
        vec![n.tcp_connects, n.tcp_disconnects],
        vec![n.tcp_connected],
        vec![private_charts],
    ];
    charts
        .iter()
        .zip(values)
        .map(|(chart, values)| ChartUpdate {
            chart: chart.clone(),
            values: values.into_iter().map(Some).collect(),
        })
}
