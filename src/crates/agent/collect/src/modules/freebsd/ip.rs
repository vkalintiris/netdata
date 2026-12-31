// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of IP, version 4 and 6.

use nd_sys::freebsd::protocols::{self, Ip, Ip6};

use super::{freebsd_module, sampled};
use crate::{ChartDef, Env, Failure, Module, ModuleDef, Start, Switch, Toggle, dim};

pub(super) const VERSION_4: ModuleDef =
    freebsd_module("net.inet.ip.stats", "ip_stats", Start::Module(start_4));
pub(super) const VERSION_6: ModuleDef =
    freebsd_module("net.inet6.ip6.stats", "ip6_stats", Start::Module(start_6));

static CHARTS_4: [ChartDef<Ip>; 4] = [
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

static CHARTS_6: [ChartDef<Ip6>; 4] = [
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

/// Several counters as one.
fn total(counters: &[u64]) -> u64 {
    counters.iter().fold(0, |sum, n| sum.wrapping_add(*n))
}

fn start_4(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS_4, protocols::ip)
}

fn start_6(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS_6, protocols::ip6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_add_up_without_a_limit_of_32_bits() {
        assert_eq!(total(&[u64::from(u32::MAX), 2]), u64::from(u32::MAX) + 2);
        assert_eq!(total(&[]), 0);
    }
}
