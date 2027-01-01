// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of TCP, UDP, IP and ICMP that FreeBSD and macOS have alike. The counters of both have the names of BSD.

#[cfg(target_os = "freebsd")]
use nd_sys::freebsd::protocols::{Icmp, Icmp6, Ip, Ip6, Tcp, Udp};
#[cfg(target_os = "macos")]
use nd_sys::macos::protocols::{Icmp, Icmp6, Ip, Ip6, Tcp, Udp};

use crate::{ChartDef, Switch, Toggle, dim};

// types of messages of version 4
const ECHO_REPLY: usize = 0;
const ECHO: usize = 8;

// and of version 6
const UNREACHABLE: usize = 1;
const TOO_BIG: usize = 2;
const TIME_EXCEEDED: usize = 3;
const PARAMETER: usize = 4;
const ECHO_6: usize = 128;
const ECHO_REPLY_6: usize = 129;
const ROUTER_SOLICIT: usize = 133;
const ROUTER_ADVERT: usize = 134;
const NEIGHBOR_SOLICIT: usize = 135;
const NEIGHBOR_ADVERT: usize = 136;
const REDIRECT: usize = 137;

/// `ipv4.tcppackets`.
pub(in crate::modules) const TCP_PACKETS: ChartDef<Tcp> = ChartDef {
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
};

/// `ipv4.tcphandshake`.
pub(in crate::modules) const TCP_HANDSHAKE: ChartDef<Tcp> = ChartDef {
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
};

/// `ipv4.tcpofo`.
pub(in crate::modules) const TCP_OUT_OF_ORDER: ChartDef<Tcp> = ChartDef {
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
};

/// `ipv4.udppackets`.
pub(in crate::modules) const UDP_PACKETS: ChartDef<Udp> = ChartDef {
    type_id: "ipv4",
    id: "udppackets",
    family: "udp",
    title: "IPv4 UDP Packets",
    units: "packets/s",
    priority: 2601,
    switch: Switch::YesNo("ipv4 UDP packets", true),
    dims: &[
        dim("InDatagrams")
            .named("received")
            .incremental(|u: &Udp| u.ipackets.into()),
        dim("OutDatagrams")
            .named("sent")
            .scale(-1, 1)
            .incremental(|u: &Udp| u.opackets.into()),
    ],
    ..ChartDef::LINE
};

/// `ipv4.icmp`.
pub(in crate::modules) const ICMP: ChartDef<Icmp> = ChartDef {
    type_id: "ipv4",
    id: "icmp",
    family: "icmp",
    title: "IPv4 ICMP Packets",
    units: "packets/s",
    priority: 2602,
    switch: Switch::YesNo("ipv4 ICMP packets", true),
    dims: &[
        dim("InMsgs")
            .named("received")
            .incremental(|i: &Icmp| received(&i.inhist, i.checksum).into()),
        dim("OutMsgs")
            .named("sent")
            .scale(-1, 1)
            .incremental(|i: &Icmp| total(&i.outhist).into()),
    ],
    ..ChartDef::LINE
};

/// `ipv4.icmp_errors`, with the switch of FreeBSD.
pub(in crate::modules) const ICMP_ERRORS: ChartDef<Icmp> = ChartDef {
    type_id: "ipv4",
    id: "icmp_errors",
    family: "icmp",
    title: "IPv4 ICMP Errors",
    units: "packets/s",
    priority: 2603,
    switch: Switch::YesNo("ipv4 ICMP errors", true),
    dims: &[
        dim("InErrors")
            .incremental(|i: &Icmp| total(&[i.badcode, i.badlen, i.checksum, i.tooshort]).into()),
        dim("OutErrors")
            .scale(-1, 1)
            .incremental(|i: &Icmp| i.error.into()),
        dim("InCsumErrors").incremental(|i: &Icmp| i.checksum.into()),
    ],
    ..ChartDef::LINE
};

/// `ipv4.icmpmsg`.
pub(in crate::modules) const ICMP_MESSAGES: ChartDef<Icmp> = ChartDef {
    type_id: "ipv4",
    id: "icmpmsg",
    family: "icmp",
    title: "IPv4 ICMP Messages",
    units: "packets/s",
    priority: 2604,
    switch: Switch::YesNo("ipv4 ICMP messages", true),
    dims: &[
        dim("InEchoReps").incremental(|i: &Icmp| count(&i.inhist, ECHO_REPLY).into()),
        dim("OutEchoReps")
            .scale(-1, 1)
            .incremental(|i: &Icmp| count(&i.outhist, ECHO_REPLY).into()),
        dim("InEchos").incremental(|i: &Icmp| count(&i.inhist, ECHO).into()),
        dim("OutEchos")
            .scale(-1, 1)
            .incremental(|i: &Icmp| count(&i.outhist, ECHO).into()),
    ],
    ..ChartDef::LINE
};

/// The charts of IP version 4.
pub(in crate::modules) static IP_4: [ChartDef<Ip>; 4] = [
    ChartDef {
        type_id: "ipv4",
        id: "packets",
        family: "packets",
        title: "IPv4 Packets",
        units: "packets/s",
        priority: 3000,
        switch: Switch::YesNo("ipv4 packets", true),
        dims: &[
            dim("InReceives")
                .named("received")
                .incremental(|i: &Ip| i.total.into()),
            dim("OutRequests")
                .named("sent")
                .scale(-1, 1)
                .incremental(|i: &Ip| i.localout.into()),
            dim("ForwDatagrams")
                .named("forwarded")
                .incremental(|i: &Ip| i.forward.into()),
            dim("InDelivers")
                .named("delivered")
                .incremental(|i: &Ip| i.delivered.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "fragsout",
        family: "fragments",
        title: "IPv4 Fragments Sent",
        units: "packets/s",
        priority: 3010,
        switch: Switch::YesNo("ipv4 fragments sent", true),
        dims: &[
            dim("FragOKs")
                .named("ok")
                .incremental(|i: &Ip| i.fragmented.into()),
            dim("FragFails")
                .named("failed")
                .scale(-1, 1)
                .incremental(|i: &Ip| i.cantfrag.into()),
            dim("FragCreates")
                .named("created")
                .incremental(|i: &Ip| i.ofragments.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "fragsin",
        family: "fragments",
        title: "IPv4 Fragments Reassembly",
        units: "packets/s",
        priority: 3011,
        switch: Switch::YesNo("ipv4 fragments assembly", true),
        dims: &[
            dim("ReasmOKs")
                .named("ok")
                .incremental(|i: &Ip| i.reassembled.into()),
            dim("ReasmFails")
                .named("failed")
                .scale(-1, 1)
                .incremental(|i: &Ip| total(&[i.fragdropped, i.fragtimeout]).into()),
            dim("ReasmReqds")
                .named("all")
                .incremental(|i: &Ip| i.fragments.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv4",
        id: "errors",
        family: "errors",
        title: "IPv4 Errors",
        units: "packets/s",
        priority: 3002,
        switch: Switch::YesNo("ipv4 errors", true),
        dims: &[
            dim("InDiscards")
                .incremental(|i: &Ip| total(&[i.badsum, i.tooshort, i.toosmall, i.toolong]).into()),
            dim("OutDiscards")
                .scale(-1, 1)
                .incremental(|i: &Ip| i.odropped.into()),
            dim("InHdrErrors").incremental(|i: &Ip| {
                total(&[i.badhlen, i.badlen, i.badoptions, i.badvers]).into()
            }),
            dim("OutNoRoutes")
                .scale(-1, 1)
                .incremental(|i: &Ip| i.noroute.into()),
            dim("InAddrErrors").incremental(|i: &Ip| i.badaddr.into()),
            dim("InUnknownProtos").incremental(|i: &Ip| i.noproto.into()),
        ],
        ..ChartDef::LINE
    },
];

/// The charts of IP version 6.
pub(in crate::modules) static IP_6: [ChartDef<Ip6>; 4] = [
    ChartDef {
        type_id: "ipv6",
        id: "packets",
        family: "packets",
        title: "IPv6 Packets",
        units: "packets/s",
        priority: 3000,
        switch: Switch::OnDemand("ipv6 packets", Toggle::Auto),
        dims: &[
            dim("received").incremental(|i: &Ip6| i.total.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|i: &Ip6| i.localout.into()),
            dim("forwarded").incremental(|i: &Ip6| i.forward.into()),
            dim("delivers")
                .scale(-1, 1)
                .incremental(|i: &Ip6| i.delivered.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "fragsout",
        family: "fragments",
        title: "IPv6 Fragments Sent",
        units: "packets/s",
        priority: 3010,
        switch: Switch::OnDemand("ipv6 fragments sent", Toggle::Auto),
        dims: &[
            dim("ok").incremental(|i: &Ip6| i.fragmented.into()),
            dim("failed")
                .scale(-1, 1)
                .incremental(|i: &Ip6| i.cantfrag.into()),
            dim("all").incremental(|i: &Ip6| i.ofragments.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "fragsin",
        family: "fragments",
        title: "IPv6 Fragments Reassembly",
        units: "packets/s",
        priority: 3011,
        switch: Switch::OnDemand("ipv6 fragments assembly", Toggle::Auto),
        dims: &[
            dim("ok").incremental(|i: &Ip6| i.reassembled.into()),
            dim("failed")
                .scale(-1, 1)
                .incremental(|i: &Ip6| i.fragdropped.into()),
            dim("timeout")
                .scale(-1, 1)
                .incremental(|i: &Ip6| i.fragtimeout.into()),
            dim("all").incremental(|i: &Ip6| i.fragments.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "errors",
        family: "errors",
        title: "IPv6 Errors",
        units: "packets/s",
        priority: 3002,
        switch: Switch::OnDemand("ipv6 errors", Toggle::Auto),
        dims: &[
            dim("InDiscards").incremental(|i: &Ip6| i.toosmall.into()),
            dim("OutDiscards")
                .scale(-1, 1)
                .incremental(|i: &Ip6| i.odropped.into()),
            dim("InHdrErrors")
                .incremental(|i: &Ip6| total(&[i.badoptions, i.badvers, i.exthdrtoolong]).into()),
            dim("InAddrErrors").incremental(|i: &Ip6| i.sources_none.into()),
            dim("InTruncatedPkts").incremental(|i: &Ip6| i.tooshort.into()),
            dim("InNoRoutes").incremental(|i: &Ip6| i.cantforward.into()),
            dim("OutNoRoutes")
                .scale(-1, 1)
                .incremental(|i: &Ip6| i.noroute.into()),
        ],
        ..ChartDef::LINE
    },
];

/// The charts of ICMP for IP version 6.
pub(in crate::modules) static ICMP_6: [ChartDef<Icmp6>; 7] = [
    ChartDef {
        type_id: "ipv6",
        id: "icmp",
        family: "icmp",
        title: "IPv6 ICMP Messages",
        units: "messages/s",
        priority: 10000,
        switch: Switch::OnDemand("icmp", Toggle::Auto),
        dims: &[
            dim("received").incremental(|i: &Icmp6| received(&i.inhist, i.checksum).into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| total(&i.outhist).into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "icmpredir",
        family: "icmp",
        title: "IPv6 ICMP Redirects",
        units: "redirects/s",
        priority: 10050,
        switch: Switch::OnDemand("icmp redirects", Toggle::Auto),
        dims: &[
            dim("received").incremental(|i: &Icmp6| count(&i.inhist, REDIRECT).into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, REDIRECT).into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "icmperrors",
        family: "icmp",
        title: "IPv6 ICMP Errors",
        units: "errors/s",
        priority: 10100,
        switch: Switch::OnDemand("icmp errors", Toggle::Auto),
        dims: &[
            dim("InErrors").incremental(|i: &Icmp6| {
                total(&[i.badcode, i.badlen, i.checksum, i.tooshort]).into()
            }),
            dim("OutErrors")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| i.error.into()),
            dim("InCsumErrors").incremental(|i: &Icmp6| i.checksum.into()),
            dim("InDestUnreachs").incremental(|i: &Icmp6| count(&i.inhist, UNREACHABLE).into()),
            dim("InPktTooBigs").incremental(|i: &Icmp6| count(&i.inhist, TOO_BIG).into()),
            dim("InTimeExcds").incremental(|i: &Icmp6| count(&i.inhist, TIME_EXCEEDED).into()),
            dim("InParmProblems").incremental(|i: &Icmp6| count(&i.inhist, PARAMETER).into()),
            dim("OutDestUnreachs")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, UNREACHABLE).into()),
            dim("OutTimeExcds")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, TIME_EXCEEDED).into()),
            dim("OutParmProblems")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, PARAMETER).into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "icmpechos",
        family: "icmp",
        title: "IPv6 ICMP Echo",
        units: "messages/s",
        priority: 10200,
        switch: Switch::OnDemand("icmp echos", Toggle::Auto),
        dims: &[
            dim("InEchos").incremental(|i: &Icmp6| count(&i.inhist, ECHO_6).into()),
            dim("OutEchos")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, ECHO_6).into()),
            dim("InEchoReplies").incremental(|i: &Icmp6| count(&i.inhist, ECHO_REPLY_6).into()),
            dim("OutEchoReplies")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, ECHO_REPLY_6).into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "icmprouter",
        family: "icmp",
        title: "IPv6 Router Messages",
        units: "messages/s",
        priority: 10400,
        switch: Switch::OnDemand("icmp router", Toggle::Auto),
        dims: &[
            dim("InSolicits").incremental(|i: &Icmp6| count(&i.inhist, ROUTER_SOLICIT).into()),
            dim("OutSolicits")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, ROUTER_SOLICIT).into()),
            dim("InAdvertisements").incremental(|i: &Icmp6| count(&i.inhist, ROUTER_ADVERT).into()),
            dim("OutAdvertisements")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, ROUTER_ADVERT).into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "icmpneighbor",
        family: "icmp",
        title: "IPv6 Neighbor Messages",
        units: "messages/s",
        priority: 10500,
        switch: Switch::OnDemand("icmp neighbor", Toggle::Auto),
        dims: &[
            dim("InSolicits").incremental(|i: &Icmp6| count(&i.inhist, NEIGHBOR_SOLICIT).into()),
            dim("OutSolicits")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, NEIGHBOR_SOLICIT).into()),
            dim("InAdvertisements")
                .incremental(|i: &Icmp6| count(&i.inhist, NEIGHBOR_ADVERT).into()),
            dim("OutAdvertisements")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, NEIGHBOR_ADVERT).into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "icmptypes",
        family: "icmp",
        title: "IPv6 ICMP Types",
        units: "messages/s",
        priority: 10700,
        switch: Switch::OnDemand("icmp types", Toggle::Auto),
        dims: &[
            dim("InType1").incremental(|i: &Icmp6| count(&i.inhist, 1).into()),
            dim("InType128").incremental(|i: &Icmp6| count(&i.inhist, 128).into()),
            dim("InType129").incremental(|i: &Icmp6| count(&i.inhist, 129).into()),
            dim("InType136").incremental(|i: &Icmp6| count(&i.inhist, 136).into()),
            dim("OutType1")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, 1).into()),
            dim("OutType128")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, 128).into()),
            dim("OutType129")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, 129).into()),
            dim("OutType133")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, 133).into()),
            dim("OutType135")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, 135).into()),
            dim("OutType143")
                .scale(-1, 1)
                .incremental(|i: &Icmp6| count(&i.outhist, 143).into()),
        ],
        ..ChartDef::LINE
    },
];

/// Several counters as one.
fn total(counters: &[u64]) -> u64 {
    counters.iter().fold(0, |sum, n| sum.wrapping_add(*n))
}

/// The messages that came. A bad code or length is counted by type too, a bad checksum is not.
fn received(by_type: &[u64], bad_checksum: u64) -> u64 {
    total(by_type).wrapping_add(bad_checksum)
}

/// The messages of one type.
fn count(by_type: &[u64], kind: usize) -> u64 {
    by_type.get(kind).copied().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_counted_by_type_and_checksum() {
        let by_type = [1, 0, 5];
        assert_eq!(received(&by_type, 2), 8);
        assert_eq!((count(&by_type, 2), count(&by_type, 9)), (5, 0));
    }

    #[test]
    fn counters_add_up_without_a_limit_of_32_bits() {
        assert_eq!(total(&[u64::from(u32::MAX), 2]), u64::from(u32::MAX) + 2);
        assert_eq!(total(&[]), 0);
    }
}
