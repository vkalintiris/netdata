// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon serves: samples, queries, the web server, the network and Netdata Cloud.

use std::sync::atomic::Ordering::Relaxed;

use nd_base::STORAGE_TIERS;
use nd_collect::{ChartDef, Cx, Dim, Instance, Value, dim};
use nd_model::Hosts;

use crate::{
    Counters, Figures, QuerySource,
    counters::{SOURCES, Taken},
    table::{Tables, counter, netdata, number},
};

/// Points stored in each tier; None for tiers that there are not.
struct Stored([Option<u64>; STORAGE_TIERS]);

const fn tier<const N: usize>(id: &'static str) -> Dim<Stored> {
    counter(id, |s: &Stored| {
        Value::or_absent(s.0.get(N).copied().flatten())
    })
}

static INGESTION: [ChartDef<Stored>; 1] = [netdata(ChartDef {
    id: "db_samples_collected",
    family: "Data Collection Samples",
    title: "Netdata Time-Series Collected Samples",
    units: "samples/s",
    priority: 131003,
    dims: &[
        tier::<0>("tier0"),
        tier::<1>("tier1"),
        tier::<2>("tier2"),
        tier::<3>("tier3"),
        tier::<4>("tier4"),
    ],
    ..ChartDef::STACKED
})];

/// One figure of each source of queries, in the order of [`QuerySource`].
struct Sources([u64; SOURCES]);

const fn source<const N: usize>(id: &'static str) -> Dim<Sources> {
    counter(id, |s: &Sources| Value::or_absent(s.0.get(N).copied()))
}

const DATA: Dim<Sources> = source::<{ QuerySource::Data as usize }>("/api/vX/data");
const WEIGHTS: Dim<Sources> = source::<{ QuerySource::Weights as usize }>("/api/vX/weights");
const BADGE: Dim<Sources> = source::<{ QuerySource::Badge as usize }>("/api/vX/badge");
const HEALTH: Dim<Sources> = source::<{ QuerySource::Health as usize }>("health");
const ML: Dim<Sources> = source::<{ QuerySource::Ml as usize }>("ml");
const EXPORTERS: Dim<Sources> = source::<{ QuerySource::Exporters as usize }>("exporters");
const BACKFILL: Dim<Sources> = source::<{ QuerySource::Backfill as usize }>("backfill");
const REPLICATION: Dim<Sources> = source::<{ QuerySource::Replication as usize }>("replication");

const ALL: &[Dim<Sources>] = &[
    DATA,
    WEIGHTS,
    BADGE,
    HEALTH,
    ML,
    EXPORTERS,
    BACKFILL,
    REPLICATION,
];

const fn queries_chart(
    id: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    dims: &'static [Dim<Sources>],
) -> ChartDef<Sources> {
    netdata(ChartDef {
        id,
        context,
        family: "Time-Series Queries",
        title,
        units,
        priority,
        dims,
        ..ChartDef::STACKED
    })
}

static QUERIES: [ChartDef<Sources>; 1] = [queries_chart(
    "queries",
    "netdata.db_queries",
    "Netdata Time-Series DB Queries",
    "queries/s",
    131000,
    ALL,
)];
static READ: [ChartDef<Sources>; 1] = [queries_chart(
    "db_samples_read",
    "",
    "Netdata Time-Series DB Samples Read",
    "samples/s",
    131001,
    ALL,
)];
static GENERATED: [ChartDef<Sources>; 1] = [queries_chart(
    "db_points_results",
    "",
    "Netdata Time-Series Points Generated",
    "points/s",
    131002,
    &[DATA, WEIGHTS, BADGE, HEALTH, ML, REPLICATION],
)];

/// The web server, with what its charts remember.
struct Web {
    clients: i64,
    requests: u64,
    average_us: u64,
    max_us: u64,
    /// The share that compression saved, times 1000.
    savings: Option<i64>,
}

const fn millis(id: &'static str, get: fn(&Web) -> Value) -> Dim<Web> {
    dim(id).scale(1, 1000).absolute(get)
}

static WEB: [ChartDef<Web>; 3] = [
    netdata(ChartDef {
        id: "clients",
        context: "netdata.http_api_clients",
        family: "HTTP API",
        title: "Netdata Web API Clients",
        units: "connected clients",
        priority: 130200,
        dims: &[number("clients", |w: &Web| w.clients.into())],
        ..ChartDef::LINE
    }),
    netdata(ChartDef {
        id: "requests",
        context: "netdata.http_api_requests",
        family: "HTTP API",
        title: "Netdata Web API Requests Received",
        units: "requests/s",
        priority: 130300,
        dims: &[counter("requests", |w: &Web| w.requests.into())],
        ..ChartDef::LINE
    }),
    netdata(ChartDef {
        id: "response_time",
        context: "netdata.http_api_response_time",
        family: "HTTP API",
        title: "Netdata Web API Response Time",
        units: "milliseconds/request",
        priority: 130500,
        dims: &[
            millis("average", |w: &Web| w.average_us.into()),
            millis("max", |w: &Web| w.max_us.into()),
        ],
        ..ChartDef::LINE
    }),
];

static COMPRESSION: [ChartDef<Web>; 1] = [netdata(ChartDef {
    id: "compression_ratio",
    context: "netdata.http_api_compression_ratio",
    family: "HTTP API",
    title: "Netdata Web API Responses Compression Savings Ratio",
    units: "percentage",
    priority: 130600,
    dims: &[millis("savings", |w: &Web| Value::or_gap(w.savings))],
    ..ChartDef::LINE
})];

#[derive(Clone, Copy)]
struct Traffic {
    received: u64,
    sent: u64,
}

const fn bits(id: &'static str, sign: i32, get: fn(&Traffic) -> Value) -> Dim<Traffic> {
    dim(id).scale(8 * sign, 1000).incremental(get)
}

static NETWORK: [ChartDef<Traffic>; 1] = [netdata(ChartDef {
    id: "network_{}",
    context: "netdata.network",
    family: "Network Traffic",
    title: "Netdata Network Traffic",
    units: "kilobits/s",
    priority: 130150,
    when: Some(|t: &Traffic| t.received != 0 || t.sent != 0),
    dims: &[
        bits("in", 1, |t: &Traffic| t.received.into()),
        bits("out", -1, |t: &Traffic| t.sent.into()),
    ],
    ..ChartDef::AREA
})];

const fn aclk<S>(
    id: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    dims: &'static [Dim<S>],
) -> ChartDef<S> {
    netdata(ChartDef {
        id,
        family: "Network Traffic",
        title,
        units,
        priority,
        dims,
        ..ChartDef::LINE
    })
}

type Stats = nd_mqtt::Stats;

const fn seconds(id: &'static str, get: fn(&Stats) -> Value) -> Dim<Stats> {
    dim(id).scale(1, 1_000_000).absolute(get)
}

static ACLK: [ChartDef<Stats>; 2] = [
    aclk(
        "aclk_mqtt_inflight",
        "Netdata ACLK MQTT In-Flight QoS1 Window",
        "messages",
        130152,
        &[
            number("in flight", |s: &Stats| s.packets_waiting_puback.into()),
            number("receive maximum", |s: &Stats| {
                u64::from(s.rx_maximum).into()
            }),
        ],
    ),
    aclk(
        "aclk_mqtt_puback_timeouts",
        "Netdata ACLK MQTT Messages Dropped Without a PUBACK",
        "messages/s",
        130156,
        &[counter("timed out", |s: &Stats| s.packets_timed_out.into())],
    ),
];

static ACLK_EXTENDED: [ChartDef<Stats>; 5] = [
    ChartDef {
        kind: nd_base::ChartType::Area,
        ..aclk(
            "network_aclk_send_queue",
            "Netdata ACLK Send Queue Size",
            "messages",
            130152,
            &[
                number("messages", |s: &Stats| s.tx_messages_queued.into()),
                number("puback wait", |s: &Stats| s.packets_waiting_puback.into()),
            ],
        )
    },
    ChartDef {
        kind: nd_base::ChartType::Area,
        ..aclk(
            "network_aclk_messages",
            "Netdata ACLK Messages",
            "messages/s",
            130153,
            &[
                counter("received", |s: &Stats| s.rx_messages_rcvd.into()),
                dim("queued")
                    .scale(-1, 1)
                    .incremental(|s: &Stats| s.tx_messages_sent.into()),
            ],
        )
    },
    aclk(
        "network_aclk_send_queue_bytes",
        "Netdata ACLK Send Queue Bytes",
        "bytes",
        130152,
        &[number("bytes", |s: &Stats| {
            (s.tx_bytes_queued as u64).into()
        })],
    ),
    aclk(
        "network_aclk_puback_wait",
        "Netdata ACLK PUBACK Max Wait",
        "seconds",
        130153,
        &[seconds("max", |s: &Stats| s.max_puback_wait_us.into())],
    ),
    aclk(
        "network_aclk_send_queue_wait",
        "Netdata ACLK Send Queue Wait (Overall/Unsent/Partial)",
        "seconds",
        130153,
        &[
            seconds("overall", |s: &Stats| s.max_send_queue_wait_us.into()),
            seconds("unsent", |s: &Stats| s.max_unsent_wait_us.into()),
            seconds("partial", |s: &Stats| s.max_partial_wait_us.into()),
        ],
    ),
];

const fn ack_millis(id: &'static str, get: fn(&Taken) -> Value) -> Dim<Taken> {
    dim(id).scale(1, 1000).absolute(get)
}

static ACKS: [ChartDef<Taken>; 1] = [aclk(
    "aclk_puback_latency_stats",
    "Netdata ACLK PubACK Latency (Min/Avg/Max)",
    "milliseconds",
    130154,
    &[
        ack_millis("min", |t: &Taken| t.min.into()),
        ack_millis("avg", |t: &Taken| t.average.into()),
        ack_millis("max", |t: &Taken| t.max.into()),
    ],
)];

pub(crate) struct Charts {
    ingestion: nd_collect::Charts<Stored>,
    queries: nd_collect::Charts<Sources>,
    read: nd_collect::Charts<Sources>,
    generated: nd_collect::Charts<Sources>,
    /// The points that were generated by those who make the chart appear.
    has_results: bool,
    web: nd_collect::Charts<Web>,
    compression: nd_collect::Charts<Web>,
    /// Totals at the last call: requests, their time, content and what it was compressed to.
    last: [u64; 4],
    average_us: Option<u64>,
    savings: Option<i64>,
    /// In the order web, statsd, streaming, Cloud.
    network: [nd_collect::Charts<Traffic>; 4],
    aclk: nd_collect::Charts<Stats>,
    aclk_extended: nd_collect::Charts<Stats>,
    acks: nd_collect::Charts<Taken>,
}

impl Charts {
    pub fn new(tables: &Tables) -> Self {
        let once = Instance::default;
        let network = tables.pulse(&NETWORK);
        let endpoint = |name: &'static str, id: &'static str| {
            network.charts(Instance::new(id).label("endpoint", name))
        };
        let labelled = || Instance::default().label("endpoint", "aclk");
        Self {
            ingestion: tables.pulse(&INGESTION).charts(once()),
            queries: tables.pulse(&QUERIES).charts(once()),
            read: tables.pulse(&READ).charts(once()),
            generated: tables.pulse(&GENERATED).charts(once()),
            has_results: false,
            web: tables.pulse(&WEB).charts(once()),
            compression: tables.pulse(&COMPRESSION).charts(once()),
            last: [0; 4],
            average_us: None,
            savings: None,
            network: [
                endpoint("web-server", "api"),
                endpoint("statsd", "statsd"),
                endpoint("streaming", "streaming"),
                endpoint("aclk", "aclk"),
            ],
            aclk: tables.pulse(&ACLK).charts(labelled()),
            aclk_extended: tables.pulse(&ACLK_EXTENDED).charts(labelled()),
            // without the label `endpoint`
            acks: tables.pulse(&ACKS).charts(once()),
        }
    }

    pub fn collect(
        &mut self,
        cx: &Cx<'_>,
        hosts: &Hosts,
        counters: &Counters,
        figures: &Figures,
        streamed: Option<(u64, u64)>,
        extended: bool,
    ) {
        let tiers = hosts.localhost().map_or(0, |host| host.tiers.len());
        let points = hosts.stored_points();
        let mut stored = Stored([None; STORAGE_TIERS]);
        for (slot, count) in stored.0.iter_mut().zip(points).take(tiers) {
            *slot = Some(count);
        }
        self.ingestion.update(cx, &stored);
        self.queries(cx, counters, figures);
        self.web(cx, counters, extended);

        let traffic = |(received, sent)| Traffic { received, sent };
        let cloud = figures.cloud.as_ref().map(|cloud| cloud.stats);
        let endpoints = [
            Some((counters.received.load(Relaxed), counters.sent.load(Relaxed))),
            figures.statsd_bytes,
            streamed,
            cloud.map(|stats| (stats.bytes_rx, stats.bytes_tx)),
        ];
        for (endpoint, bytes) in self.network.iter_mut().zip(endpoints) {
            if let Some(bytes) = bytes {
                endpoint.update(cx, &traffic(bytes));
            }
        }

        let taken = counters.acks.take();
        if let Some(stats) = cloud {
            self.aclk.update(cx, &stats);
            if extended {
                self.aclk_extended.update(cx, &stats);
            }
            self.acks.update(cx, &taken);
        }
    }

    fn queries(&mut self, cx: &Cx<'_>, counters: &Counters, figures: &Figures) {
        let mut made = Sources([0; SOURCES]);
        let mut read = Sources([0; SOURCES]);
        let mut generated = Sources([0; SOURCES]);
        for (at, query) in counters.queries.iter().enumerate() {
            if let (Some(m), Some(r), Some(g)) = (
                made.0.get_mut(at),
                read.0.get_mut(at),
                generated.0.get_mut(at),
            ) {
                *m = query.queries.load(Relaxed);
                *r = query.points_read.load(Relaxed);
                *g = query.points_generated.load(Relaxed);
            }
        }
        if let Some(health) = made.0.get_mut(QuerySource::Health as usize) {
            *health += figures.health_queries;
        }
        for (source, told) in &figures.queried {
            let at = *source as usize;
            if let (Some(m), Some(r), Some(g)) = (
                made.0.get_mut(at),
                read.0.get_mut(at),
                generated.0.get_mut(at),
            ) {
                *m += told.queries;
                *r += told.points_read;
                *g += told.points_generated;
            }
        }
        self.queries.update(cx, &made);
        self.read.update(cx, &read);
        let has = |source: QuerySource| generated.0.get(source as usize).is_some_and(|n| *n != 0);
        self.has_results |= has(QuerySource::Data) || has(QuerySource::Replication);
        if self.has_results {
            self.generated.update(cx, &generated);
        }
    }

    fn web(&mut self, cx: &Cx<'_>, counters: &Counters, extended: bool) {
        let now = [
            counters.requests.load(Relaxed),
            counters.request_us.load(Relaxed),
            counters.content.load(Relaxed),
            counters.compressed.load(Relaxed),
        ];
        let [requests, took, content, compressed] =
            std::array::from_fn(|at| match (now.get(at), self.last.get(at)) {
                (Some(now), Some(last)) => now.saturating_sub(*last),
                _ => 0,
            });
        self.last = now;
        // without requests the average of the last ones stays
        self.average_us = took.checked_div(requests).or(self.average_us);
        if content != 0 && content >= compressed {
            let savings = u128::from(content - compressed) * 100_000 / u128::from(content);
            self.savings = i64::try_from(savings).ok();
        }
        let average_us = self.average_us.unwrap_or(0);
        let max = counters.request_max_us.swap(0, Relaxed);
        let web = Web {
            clients: counters.clients.load(Relaxed),
            requests: now.first().copied().unwrap_or(0),
            average_us,
            max_us: if max == 0 { average_us } else { max },
            savings: self.savings,
        };
        self.web.update(cx, &web);
        if extended {
            self.compression.update(cx, &web);
        }
    }
}
