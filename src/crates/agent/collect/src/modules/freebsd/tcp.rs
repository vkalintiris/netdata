// SPDX-License-Identifier: GPL-3.0-or-later
//! TCP: connections and counters.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const STATES: ModuleDef =
    freebsd_module("net.inet.tcp.states", "tcp_states", Start::Module(start));
pub(super) const COUNTERS: ModuleDef =
    freebsd_module("net.inet.tcp.stats", "tcp_stats", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
