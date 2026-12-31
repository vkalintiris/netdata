// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of ICMP, for IP version 4 and 6.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const VERSION_4: ModuleDef =
    freebsd_module("net.inet.icmp.stats", "icmp_stats", Start::Module(start));
pub(super) const VERSION_6: ModuleDef =
    freebsd_module("net.inet6.icmp6.stats", "icmp6_stats", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
