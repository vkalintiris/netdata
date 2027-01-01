// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of TCP, UDP, IP and ICMP, each protocol from its own value of `sysctl()`. One that the system does not
//! give, as TCP to a process without root, has no charts: the others stay.

use nd_sys::macos::protocols::{self, Tcp, Udp};

use super::macos_module;
use crate::modules::common::{protocols as common, sampled};
use crate::{ChartDef, Cx, Env, Failure, Module, ModuleDef, Start, Switch, Toggle, dim};

pub(super) const MODULE: ModuleDef =
    macos_module("sysctl", "sysctl_protocols", "sysctl", Start::Module(start));

static TCP: [ChartDef<Tcp>; 7] = [
    common::TCP_PACKETS,
    ChartDef {
        type_id: "ipv4",
        id: "tcperrors",
        family: "tcp",
        title: "IPv4 TCP Errors",
        units: "packets/s",
        priority: 2700,
        switch: Switch::YesNo("ipv4 TCP errors", true),
        dims: &[
            dim("InErrs").incremental(|t: &Tcp| (t.head.rcvbadoff + t.head.rcvshort).into()),
            dim("InCsumErrors").incremental(|t: &Tcp| t.head.rcvbadsum.into()),
            dim("RetransSegs")
                .scale(-1, 1)
                .incremental(|t: &Tcp| t.head.sndrexmitpack.into()),
        ],
        ..ChartDef::LINE
    },
    common::TCP_HANDSHAKE,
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
                .incremental(|t: &Tcp| t.head.rcvmemdrop.into()),
            dim("TCPAbortOnTimeout")
                .named("timeout")
                .incremental(|t: &Tcp| t.persistdrop.into()),
        ],
        ..ChartDef::LINE
    },
    common::TCP_OUT_OF_ORDER,
    // C built with an SDK of release 16 or later has no `failed` either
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
                .incremental(|t: &Tcp| t.sc_recvcookie.into()),
            dim("SyncookiesSent")
                .named("sent")
                .scale(-1, 1)
                .incremental(|t: &Tcp| t.sc_sendcookie.into()),
        ],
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
            dim("InCEPkts")
                .named("CEP")
                .incremental(|t: &Tcp| t.ecn_recv_ce.into()),
            // connections whose peer refused ECN: the source that C has
            dim("InNoECTPkts")
                .named("NoECTP")
                .scale(-1, 1)
                .incremental(|t: &Tcp| t.ecn_not_supported.into()),
        ],
        ..ChartDef::LINE
    },
];

// the errors are in another order than on FreeBSD
static UDP: [ChartDef<Udp>; 2] = [
    common::UDP_PACKETS,
    ChartDef {
        type_id: "ipv4",
        id: "udperrors",
        family: "udp",
        title: "IPv4 UDP Errors",
        units: "events/s",
        priority: 2701,
        switch: Switch::YesNo("ipv4 UDP errors", true),
        dims: &[
            dim("RcvbufErrors").incremental(|u: &Udp| u.fullsock.into()),
            dim("InErrors").incremental(|u: &Udp| (u.hdrops + u.badlen).into()),
            dim("NoPorts").incremental(|u: &Udp| u.noport.into()),
            dim("InCsumErrors").incremental(|u: &Udp| u.badsum.into()),
            dim("IgnoredMulti").incremental(|u: &Udp| u.filtermcast.into()),
        ],
        ..ChartDef::LINE
    },
];

// C has one option for both charts of ICMP
static ICMP: [ChartDef<protocols::Icmp>; 3] = [
    common::ICMP,
    ChartDef {
        switch: Switch::YesNo("ipv4 ICMP packets", true),
        ..common::ICMP_ERRORS
    },
    common::ICMP_MESSAGES,
];

/// The protocols, each with its own source: one that fails takes nothing from the others.
struct Protocols {
    sources: Vec<Box<dyn Module>>,
}

impl Module for Protocols {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mut result = Ok(());
        for source in &mut self.sources {
            result = result.and(source.collect(cx));
        }
        result
    }
}

impl Protocols {
    /// Those of `sources` that started. For each other one line in the log.
    fn of(
        sources: impl IntoIterator<Item = (&'static str, Result<Box<dyn Module>, Failure>)>,
    ) -> Result<Box<dyn Module>, Failure> {
        let mut started = Vec::new();
        for (name, source) in sources {
            match source {
                Ok(source) => started.push(source),
                Err(why) => tracing::info!("no charts of {name}: {why}"),
            }
        }
        if started.is_empty() {
            return Err(Failure::disable("it has no charts"));
        }
        Ok(Box::new(Self { sources: started }))
    }
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    // in the order of C
    Protocols::of([
        ("TCP", sampled(env, &TCP, protocols::tcp)),
        ("UDP", sampled(env, &UDP, protocols::udp)),
        ("ICMP", sampled(env, &ICMP, protocols::icmp)),
        ("IPv4", sampled(env, &common::IP_4, protocols::ip)),
        ("IPv6", sampled(env, &common::IP_6, protocols::ip6)),
        ("ICMPv6", sampled(env, &common::ICMP_6, protocols::icmp6)),
    ])
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io;
    use std::path::Path;

    use super::*;
    use crate::Rig;

    thread_local! {
        static SENT: Cell<u64> = const { Cell::new(0) };
    }

    /// Only `opackets` counts.
    fn fake_udp() -> io::Result<Udp> {
        let mut udp = protocols::udp()?;
        SENT.set(SENT.get() + 10);
        udp.opackets = SENT.get();
        Ok(udp)
    }

    fn refused() -> io::Result<Tcp> {
        Err(io::ErrorKind::PermissionDenied.into())
    }

    #[test]
    fn a_source_that_is_not_there_takes_nothing_from_the_others() {
        let mut rig = Rig::start_with(&MODULE, Path::new("/"), [], |env| {
            Protocols::of([
                ("TCP", sampled(env, &TCP, refused)),
                ("UDP", sampled(env, &UDP, fake_udp)),
            ])
        })
        .expect("UDP");
        rig.collect().expect("a tick");
        rig.after(1).expect("a tick");
        let packets = rig.recorder.chart("ipv4.udppackets").expect("the chart");
        assert_eq!(packets.value("OutDatagrams"), Some(30));
        assert!(rig.recorder.chart("ipv4.udperrors").is_some());
        assert!(rig.recorder.chart("ipv4.tcppackets").is_none());
    }

    #[test]
    fn nothing_to_chart_ends_the_module() {
        let off = ["ipv4 UDP packets", "ipv4 UDP errors"]
            .map(|option| ("plugin:macos:sysctl", option, "no"));
        let started = Rig::start_with(&MODULE, Path::new("/"), off, |env| {
            Protocols::of([("UDP", sampled(env, &UDP, fake_udp))])
        });
        assert!(started.is_err());
    }

    #[test]
    fn this_system_has_them() {
        let mut rig = Rig::start(&MODULE, Path::new("/"), []).expect("charts");
        rig.collect().expect("a tick");
        for id in [
            "ipv4.udppackets",
            "ipv4.icmp",
            "ipv4.packets",
            "ipv6.icmptypes",
        ] {
            assert!(rig.recorder.chart(id).is_some(), "{id}");
        }
    }
}
