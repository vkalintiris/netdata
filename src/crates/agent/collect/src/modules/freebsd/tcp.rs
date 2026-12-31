// SPDX-License-Identifier: GPL-3.0-or-later
//! TCP: connections and counters.

use nd_sys::freebsd::protocols::{self, Tcp, TcpHead};

use super::{freebsd_module, sampled};
use crate::{ChartDef, Env, Failure, Module, ModuleDef, Start, Switch, Toggle, Value, dim};

pub(super) const STATES: ModuleDef = freebsd_module(
    "net.inet.tcp.states",
    "tcp_states",
    Start::Module(start_states),
);
pub(super) const COUNTERS: ModuleDef = freebsd_module(
    "net.inet.tcp.stats",
    "tcp_stats",
    Start::Module(start_counters),
);

static CONNECTIONS: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "ipv4",
    id: "tcpsock",
    family: "tcp",
    title: "IPv4 TCP Connections",
    units: "active connections",
    priority: 2500,
    dims: &[dim("CurrEstab")
        .named("connections")
        .absolute(|n| (*n).into())],
    ..ChartDef::LINE
}];

static CHARTS: [ChartDef<Tcp>; 8] = [
    ChartDef {
        type_id: "ipv4",
        id: "tcppackets",
        family: "tcp",
        title: "IPv4 TCP Packets",
        units: "packets/s",
        priority: 2600,
        switch: Switch::YesNo("ipv4 TCP packets", true),
        dims: &[
            dim("InSegs")
                .named("received")
                .incremental(|t: &Tcp| t.head.rcvtotal.into()),
            dim("OutSegs")
                .named("sent")
                .scale(-1, 1)
                .incremental(|t: &Tcp| t.head.sndtotal.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "tcperrors",
        family: "tcp",
        title: "IPv4 TCP Errors",
        units: "packets/s",
        priority: 2700,
        switch: Switch::YesNo("ipv4 TCP errors", true),
        dims: &[
            dim("InErrs").incremental(|t: &Tcp| input_errors(&t.head).into()),
            dim("InCsumErrors").incremental(|t: &Tcp| t.head.rcvbadsum.into()),
            dim("RetransSegs")
                .scale(-1, 1)
                .incremental(|t: &Tcp| t.head.sndrexmitpack.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "tcphandshake",
        family: "tcp",
        title: "IPv4 TCP Handshake Issues",
        units: "events/s",
        priority: 2900,
        switch: Switch::YesNo("ipv4 TCP handshake issues", true),
        dims: &[
            dim("EstabResets").incremental(|t: &Tcp| t.head.drops.into()),
            dim("ActiveOpens").incremental(|t: &Tcp| t.head.connattempt.into()),
            dim("PassiveOpens").incremental(|t: &Tcp| t.head.accepts.into()),
            dim("AttemptFails").incremental(|t: &Tcp| t.head.conndrops.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "tcpconnaborts",
        family: "tcp",
        title: "TCP Connection Aborts",
        units: "connections/s",
        priority: 3010,
        switch: Switch::OnDemand("TCP connection aborts", Toggle::Auto),
        dims: &[
            dim("TCPAbortOnData")
                .named("baddata")
                .incremental(|t: &Tcp| t.head.rcvpackafterwin.into()),
            dim("TCPAbortOnClose")
                .named("userclosed")
                .incremental(|t: &Tcp| t.head.rcvafterclose.into()),
            dim("TCPAbortOnMemory")
                .named("nomemory")
                .incremental(|t: &Tcp| t.head.rcvreassfull.into()),
            dim("TCPAbortOnTimeout")
                .named("timeout")
                .incremental(|t: &Tcp| t.head.persistdrop.into()),
            dim("TCPAbortOnLinger")
                .named("linger")
                .incremental(|t: &Tcp| t.middle.finwait2_drops.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "tcpofo",
        family: "tcp",
        title: "TCP Out-Of-Order Queue",
        units: "packets/s",
        priority: 3050,
        switch: Switch::OnDemand("TCP out-of-order queue", Toggle::Auto),
        dims: &[dim("TCPOFOQueue")
            .named("inqueue")
            .incremental(|t: &Tcp| t.head.rcvoopack.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "tcpsyncookies",
        family: "tcp",
        title: "TCP SYN Cookies",
        units: "packets/s",
        priority: 3100,
        switch: Switch::OnDemand("TCP SYN cookies", Toggle::Auto),
        dims: &[
            dim("SyncookiesRecv")
                .named("received")
                .incremental(|t: &Tcp| t.head.sc_recvcookie.into()),
            dim("SyncookiesSent")
                .named("sent")
                .scale(-1, 1)
                .incremental(|t: &Tcp| t.head.sc_sendcookie.into()),
            dim("SyncookiesFailed")
                .named("failed")
                .scale(-1, 1)
                .incremental(|t: &Tcp| Value::or_absent(refused_cookies(t))),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "tcplistenissues",
        family: "tcp",
        title: "TCP Listen Socket Issues",
        units: "packets/s",
        priority: 3015,
        switch: Switch::OnDemand("TCP listen issues", Toggle::Auto),
        dims: &[dim("ListenOverflows")
            .named("overflows")
            .incremental(|t: &Tcp| t.head.listendrop.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "ecnpkts",
        family: "ecn",
        title: "IPv4 ECN Statistics",
        units: "packets/s",
        priority: 8700,
        switch: Switch::OnDemand("ECN packets", Toggle::Auto),
        dims: &[
            dim("InCEPkts").incremental(|t: &Tcp| t.tail.ecn_rcvce.into()),
            dim("InECT0Pkts").incremental(|t: &Tcp| t.tail.ecn_rcvect0.into()),
            dim("InECT1Pkts").incremental(|t: &Tcp| t.tail.ecn_rcvect1.into()),
            dim("OutECT0Pkts").incremental(|t: &Tcp| t.tail.ecn_sndect0.into()),
            dim("OutECT1Pkts").incremental(|t: &Tcp| t.tail.ecn_sndect1.into()),
        ],
        ..ChartDef::LINE
    },
];

/// What could not be taken for a segment.
fn input_errors(tcp: &TcpHead) -> u64 {
    tcp.rcvbadoff
        .wrapping_add(tcp.rcvreassfull)
        .wrapping_add(tcp.rcvshort)
}

/// SYN cookies that came and were refused. Release 14 does not count them.
fn refused_cookies(tcp: &Tcp) -> Option<u64> {
    let rejected = tcp.rejected?;
    Some(rejected.sc_spurcookie.wrapping_add(rejected.sc_failcookie))
}

fn start_states(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CONNECTIONS, protocols::tcp_established)
}

fn start_counters(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS, protocols::tcp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rig;

    #[test]
    fn refused_cookies_and_bad_input_are_sums() {
        let mut tcp = protocols::tcp().expect("tcpstat");
        (tcp.head.rcvbadoff, tcp.head.rcvreassfull, tcp.head.rcvshort) = (1, 2, 4);
        assert_eq!(input_errors(&tcp.head), 7);
        if let Some(rejected) = &mut tcp.rejected {
            (rejected.sc_spurcookie, rejected.sc_failcookie) = (3, 5);
            assert_eq!(refused_cookies(&tcp), Some(8));
        }
        tcp.rejected = None;
        assert_eq!(refused_cookies(&tcp), None);
    }

    #[test]
    fn a_module_without_charts_ends() {
        let root = std::path::Path::new("/");
        let off = [("plugin:freebsd:net.inet.tcp.states", "unused", "no")];
        assert!(Rig::start(&STATES, root, off).is_ok());
        let off = [
            "ipv4 TCP packets",
            "ipv4 TCP errors",
            "ipv4 TCP handshake issues",
            "TCP connection aborts",
            "TCP out-of-order queue",
            "TCP SYN cookies",
            "TCP listen issues",
            "ECN packets",
        ]
        .map(|option| ("plugin:freebsd:net.inet.tcp.stats", option, "no"));
        assert!(Rig::start(&COUNTERS, root, off).is_err());
    }
}
