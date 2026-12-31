// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of UDP.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const MODULE: ModuleDef =
    freebsd_module("net.inet.udp.stats", "udp_stats", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
