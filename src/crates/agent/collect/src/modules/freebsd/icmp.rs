// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of ICMP, for IP version 4 and 6.

use nd_sys::freebsd::protocols::{self, Icmp};

use super::{freebsd_module, sampled};
use crate::modules::common::protocols as common;
use crate::{ChartDef, Env, Failure, Module, ModuleDef, Start};

pub(super) const VERSION_4: ModuleDef =
    freebsd_module("net.inet.icmp.stats", "icmp_stats", Start::Module(start_4));
pub(super) const VERSION_6: ModuleDef = freebsd_module(
    "net.inet6.icmp6.stats",
    "icmp6_stats",
    Start::Module(start_6),
);

static CHARTS_4: [ChartDef<Icmp>; 3] = [common::ICMP, common::ICMP_ERRORS, common::ICMP_MESSAGES];

fn start_4(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS_4, protocols::icmp)
}

fn start_6(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &common::ICMP_6, protocols::icmp6)
}
