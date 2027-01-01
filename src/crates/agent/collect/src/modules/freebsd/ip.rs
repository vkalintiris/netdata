// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of IP, version 4 and 6.

use nd_sys::freebsd::protocols;

use super::{freebsd_module, sampled};
use crate::modules::common::protocols as common;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const VERSION_4: ModuleDef =
    freebsd_module("net.inet.ip.stats", "ip_stats", Start::Module(start_4));
pub(super) const VERSION_6: ModuleDef =
    freebsd_module("net.inet6.ip6.stats", "ip6_stats", Start::Module(start_6));

fn start_4(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &common::IP_4, protocols::ip)
}

fn start_6(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &common::IP_6, protocols::ip6)
}
