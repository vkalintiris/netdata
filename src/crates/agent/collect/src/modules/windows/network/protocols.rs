// SPDX-License-Identifier: GPL-3.0-or-later
//! The packets and errors of the protocols, one object of counters each, and the TCP segments of IPv4 and IPv6 together.

use nd_collect_framework::perf::{Object, Reader, Row, Snapshot};

use super::super::Env;
use crate::{ChartDef, Charts, Cx, Dim, Failure, Instance, Value, dim};

const IP_COUNTERS: &[&str] = &[
    "Datagrams Received/sec",
    "Datagrams Sent/sec",
    "Datagrams Forwarded/sec",
    "Datagrams Received Delivered/sec",
    "Datagrams Received Discarded",
    "Datagrams Outbound Discarded",
    "Datagrams Received Header Errors",
    "Datagrams Received Address Errors",
    "Datagrams Received Unknown Protocol",
    "Datagrams Outbound No Route",
];
const TCP_COUNTERS: &[&str] = &["Segments Received/sec", "Segments Sent/sec"];
const UDP_COUNTERS: &[&str] = &["Datagrams Received/sec", "Datagrams Sent/sec"];
/// ICMPv6 has no timestamps; asking for them there only logs that they are missing.
const ICMP_COUNTERS: &[&str] = &[
    "Messages Received/sec",
    "Messages Sent/sec",
    "Received Echo Reply/sec",
    "Sent Echo Reply/sec",
    "Received Dest. Unreachable",
    "Sent Destination Unreachable",
    "Received Redirect/sec",
    "Sent Redirect/sec",
    "Received Echo/sec",
    "Sent Echo/sec",
    "Received Time Exceeded",
    "Sent Time Exceeded",
    "Received Parameter Problem",
    "Sent Parameter Problem",
    "Received Timestamp/sec",
    "Sent Timestamp/sec",
    "Received Timestamp Reply/sec",
    "Sent Timestamp Reply/sec",
];
/// Of [`ICMP_COUNTERS`] and of [`ICMP_TYPES`], those of both versions.
const ICMP_V6: usize = 14;
const ICMP_V6_TYPES: usize = 12;

static IPV4: Object = Object {
    name: "IPv4",
    counters: IP_COUNTERS,
};
static IPV6: Object = Object {
    name: "IPv6",
    counters: IP_COUNTERS,
};
static TCPV4: Object = Object {
    name: "TCPv4",
    counters: TCP_COUNTERS,
};
static TCPV6: Object = Object {
    name: "TCPv6",
    counters: TCP_COUNTERS,
};
static UDPV4: Object = Object {
    name: "UDPv4",
    counters: UDP_COUNTERS,
};
static UDPV6: Object = Object {
    name: "UDPv6",
    counters: UDP_COUNTERS,
};
static ICMP: Object = Object {
    name: "ICMP",
    counters: ICMP_COUNTERS,
};
static ICMPV6: Object = Object {
    name: "ICMPv6",
    counters: ICMP_COUNTERS.split_at(ICMP_V6).0,
};

/// A dimension of what came in; what goes out is drawn below zero.
macro_rules! incoming {
    ($id:literal, $counter:literal) => {
        dim($id).incremental(|o: &Row| o.raw($counter))
    };
}
macro_rules! outgoing {
    ($id:literal, $counter:literal) => {
        dim($id).scale(-1, 1).incremental(|o: &Row| o.raw($counter))
    };
}
static IP_PACKETS: [Dim<Row>; 4] = [
    incoming!("received", "Datagrams Received/sec"),
    outgoing!("sent", "Datagrams Sent/sec"),
    outgoing!("forwarded", "Datagrams Forwarded/sec"),
    incoming!("delivered", "Datagrams Received Delivered/sec"),
];
static IP_ERRORS: [Dim<Row>; 6] = [
    incoming!("InDiscards", "Datagrams Received Discarded"),
    outgoing!("OutDiscards", "Datagrams Outbound Discarded"),
    incoming!("InHdrErrors", "Datagrams Received Header Errors"),
    incoming!("InAddrErrors", "Datagrams Received Address Errors"),
    incoming!("InUnknownProtos", "Datagrams Received Unknown Protocol"),
    outgoing!("OutNoRoutes", "Datagrams Outbound No Route"),
];
static SEGMENTS: [Dim<Row>; 2] = [
    incoming!("received", "Segments Received/sec"),
    outgoing!("sent", "Segments Sent/sec"),
];
static DATAGRAMS: [Dim<Row>; 2] = [
    incoming!("received", "Datagrams Received/sec"),
    outgoing!("sent", "Datagrams Sent/sec"),
];
static MESSAGES: [Dim<Row>; 2] = [
    incoming!("received", "Messages Received/sec"),
    outgoing!("sent", "Messages Sent/sec"),
];

macro_rules! icmp_type {
    ($in_id:literal, $in_name:literal, $in:literal, $out_id:literal, $out_name:literal, $out:literal) => {
        [
            dim($in_id)
                .named($in_name)
                .incremental(|o: &Row| o.raw($in)),
            dim($out_id)
                .named($out_name)
                .scale(-1, 1)
                .incremental(|o: &Row| o.raw($out)),
        ]
    };
}

static ICMP_TYPES: [[Dim<Row>; 2]; 8] = [
    icmp_type!(
        "InType0",
        "InEchoReps",
        "Received Echo Reply/sec",
        "OutType0",
        "OutEchoReps",
        "Sent Echo Reply/sec"
    ),
    icmp_type!(
        "InType3",
        "InDestUnreachs",
        "Received Dest. Unreachable",
        "OutType3",
        "OutDestUnreachs",
        "Sent Destination Unreachable"
    ),
    icmp_type!(
        "InType5",
        "InRedirects",
        "Received Redirect/sec",
        "OutType5",
        "OutRedirects",
        "Sent Redirect/sec"
    ),
    icmp_type!(
        "InType8",
        "InEchos",
        "Received Echo/sec",
        "OutType8",
        "OutEchos",
        "Sent Echo/sec"
    ),
    icmp_type!(
        "InType11",
        "InTimeExcds",
        "Received Time Exceeded",
        "OutType11",
        "OutTimeExcds",
        "Sent Time Exceeded"
    ),
    icmp_type!(
        "InType12",
        "InParmProbs",
        "Received Parameter Problem",
        "OutType12",
        "OutParmProbs",
        "Sent Parameter Problem"
    ),
    icmp_type!(
        "InType13",
        "InTimestamps",
        "Received Timestamp/sec",
        "OutType13",
        "OutTimestamps",
        "Sent Timestamp/sec"
    ),
    icmp_type!(
        "InType14",
        "InTimestampReps",
        "Received Timestamp Reply/sec",
        "OutType14",
        "OutTimestampReps",
        "Sent Timestamp Reply/sec"
    ),
];

const fn chart(
    type_id: &'static str,
    id: &'static str,
    family: &'static str,
    title: &'static str,
    priority: i32,
    dims: &'static [Dim<Row>],
) -> ChartDef<Row> {
    ChartDef {
        type_id,
        id,
        family,
        title,
        units: "packets/s",
        priority,
        dims,
        ..ChartDef::AREA
    }
}

static IPV4_CHARTS: [ChartDef<Row>; 2] = [
    chart(
        "ipv4",
        "packets",
        "packets",
        "IPv4 Packets",
        5000,
        &IP_PACKETS,
    ),
    chart("ipv4", "errors", "errors", "IPv4 Errors", 5050, &IP_ERRORS),
];
static IPV6_CHARTS: [ChartDef<Row>; 2] = [
    chart(
        "ipv6",
        "packets",
        "packets",
        "IPv6 Packets",
        6000,
        &IP_PACKETS,
    ),
    chart("ipv6", "errors", "errors", "IPv6 Errors", 6005, &IP_ERRORS),
];
static TCPV4_CHARTS: [ChartDef<Row>; 1] = [chart(
    "ipv4",
    "tcppackets",
    "tcp",
    "IPv4 TCP Packets",
    5170,
    &SEGMENTS,
)];
static TCPV6_CHARTS: [ChartDef<Row>; 1] = [chart(
    "ipv6",
    "tcppackets",
    "tcp6",
    "IPv6 TCP Packets",
    6130,
    &SEGMENTS,
)];
static UDPV4_CHARTS: [ChartDef<Row>; 1] = [chart(
    "ipv4",
    "udppackets",
    "udp",
    "IPv4 UDP Packets",
    5250,
    &DATAGRAMS,
)];
static UDPV6_CHARTS: [ChartDef<Row>; 1] = [chart(
    "ipv6",
    "udppackets",
    "udp6",
    "IPv6 UDP Packets",
    6205,
    &DATAGRAMS,
)];
static ICMP_CHARTS: [ChartDef<Row>; 2] = [
    chart("ipv4", "icmp", "icmp", "IPv4 ICMP Packets", 5200, &MESSAGES),
    chart(
        "ipv4",
        "icmpmsg",
        "icmp",
        "IPv4 ICMP Packets",
        5205,
        ICMP_TYPES.as_flattened(),
    ),
];
static ICMPV6_CHARTS: [ChartDef<Row>; 2] = [
    chart(
        "ipv6",
        "icmp",
        "icmp6",
        "IPv6 ICMP Packets",
        6145,
        &MESSAGES,
    ),
    chart(
        "ipv6",
        "icmpmsg",
        "icmp",
        "IPv6 ICMP Packets",
        6146,
        ICMP_TYPES.as_flattened().split_at(ICMP_V6_TYPES).0,
    ),
];

static PROTOCOLS: [(&Object, &[ChartDef<Row>]); 8] = [
    (&IPV4, &IPV4_CHARTS),
    (&IPV6, &IPV6_CHARTS),
    (&TCPV4, &TCPV4_CHARTS),
    (&TCPV6, &TCPV6_CHARTS),
    (&UDPV4, &UDPV4_CHARTS),
    (&UDPV6, &UDPV6_CHARTS),
    (&ICMP, &ICMP_CHARTS),
    (&ICMPV6, &ICMPV6_CHARTS),
];

pub(super) fn objects() -> impl Iterator<Item = &'static Object> {
    PROTOCOLS.iter().map(|(object, _)| *object)
}

/// Segments of TCP.
#[derive(Default)]
struct Segments {
    received: u64,
    sent: u64,
}

static TCP_CHARTS: [ChartDef<Segments>; 1] = [ChartDef {
    type_id: "ip",
    id: "tcppackets",
    family: "tcp",
    title: "TCP Packets",
    units: "packets/s",
    priority: 4200,
    dims: &[
        dim("received").incremental(|s: &Segments| Value::from(s.received)),
        dim("sent")
            .scale(-1, 1)
            .incremental(|s: &Segments| Value::from(s.sent)),
    ],
    ..ChartDef::AREA
}];

struct Protocol {
    reader: Reader,
    charts: Charts<Row>,
    is_tcp: bool,
}

pub(super) struct Protocols {
    all: Vec<Protocol>,
    tcp: Charts<Segments>,
}

impl Protocols {
    pub fn new(env: &Env) -> Self {
        let protocol = |(object, charts): &(&'static Object, &'static [ChartDef<Row>])| Protocol {
            reader: Reader::new(object),
            charts: env.table(charts).charts(Instance::default()),
            is_tcp: object.counters == TCP_COUNTERS,
        };
        Self {
            all: PROTOCOLS.iter().map(protocol).collect(),
            tcp: env.table(&TCP_CHARTS).charts(Instance::default()),
        }
    }

    pub fn collect(&mut self, cx: &Cx<'_>, snapshot: &Snapshot<'_>) -> Result<(), Failure> {
        let mut segments = Segments::default();
        let mut versions = 0;
        for protocol in &mut self.all {
            // without the object the charts stay and get a gap
            let Some(row) = protocol.reader.read(snapshot)?.and_then(<[Row]>::first) else {
                continue;
            };
            if row.is_new() {
                protocol.charts.restart_rates();
                if protocol.is_tcp {
                    self.tcp.restart_rates();
                }
            }
            protocol.charts.update(cx, row);
            if protocol.is_tcp
                && let (Some(received), Some(sent)) = (
                    row.sample("Segments Received/sec"),
                    row.sample("Segments Sent/sec"),
                )
            {
                segments.received = segments.received.wrapping_add(received.value);
                segments.sent = segments.sent.wrapping_add(sent.value);
                versions += 1;
            }
        }
        // half of the sum would look like a fall of the traffic, and the other half like a burst
        if versions == 2 {
            self.tcp.update(cx, &segments);
        }
        Ok(())
    }
}
