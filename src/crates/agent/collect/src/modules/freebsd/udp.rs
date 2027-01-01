// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of UDP.

use nd_sys::freebsd::protocols::{self, Udp};

use super::{freebsd_module, sampled};
use crate::modules::common::protocols as common;
use crate::{ChartDef, Env, Failure, Module, ModuleDef, Start, Switch, dim};

pub(super) const MODULE: ModuleDef =
    freebsd_module("net.inet.udp.stats", "udp_stats", Start::Module(start));

static CHARTS: [ChartDef<Udp>; 2] = [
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
            dim("InErrors").incremental(|u: &Udp| u.hdrops.wrapping_add(u.badlen).into()),
            dim("NoPorts").incremental(|u: &Udp| u.noport.into()),
            dim("RcvbufErrors").incremental(|u: &Udp| u.fullsock.into()),
            dim("InCsumErrors").incremental(|u: &Udp| u.badsum.into()),
            dim("IgnoredMulti").incremental(|u: &Udp| u.filtermcast.into()),
        ],
        ..ChartDef::LINE
    },
];

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS, protocols::udp)
}
