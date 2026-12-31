// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of ICMP, for IP version 4 and 6.

use nd_sys::freebsd::protocols::{self, Icmp, Icmp6};

use super::{freebsd_module, sampled};
use crate::{ChartDef, Env, Failure, Module, ModuleDef, Start, Switch, Toggle, dim};

pub(super) const VERSION_4: ModuleDef =
    freebsd_module("net.inet.icmp.stats", "icmp_stats", Start::Module(start_4));
pub(super) const VERSION_6: ModuleDef = freebsd_module(
    "net.inet6.icmp6.stats",
    "icmp6_stats",
    Start::Module(start_6),
);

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

static CHARTS_4: [ChartDef<Icmp>; 3] = [
    ChartDef {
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
    },
    ChartDef {
        type_id: "ipv4",
        id: "icmp_errors",
        family: "icmp",
        title: "IPv4 ICMP Errors",
        units: "packets/s",
        priority: 2603,
        switch: Switch::YesNo("ipv4 ICMP errors", true),
        dims: &[
            dim("InErrors").incremental(|i: &Icmp| {
                total(&[i.badcode, i.badlen, i.checksum, i.tooshort]).into()
            }),
            dim("OutErrors")
                .scale(-1, 1)
                .incremental(|i: &Icmp| i.error.into()),
            dim("InCsumErrors").incremental(|i: &Icmp| i.checksum.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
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
    },
];

static CHARTS_6: [ChartDef<Icmp6>; 7] = [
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

fn start_4(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS_4, protocols::icmp)
}

fn start_6(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS_6, protocols::icmp6)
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
}
