// SPDX-License-Identifier: GPL-3.0-or-later
//! Interrupts of devices and of software, and the queues of the network.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const BY_SOURCE: ModuleDef =
    freebsd_module("hw.intrcnt", "hw_intr", Start::Module(start));
pub(super) const DEVICE: ModuleDef =
    freebsd_module("vm.stats.sys.v_intr", "dev_intr", Start::Module(start));
pub(super) const SOFTWARE: ModuleDef =
    freebsd_module("vm.stats.sys.v_soft", "soft_intr", Start::Module(start));
pub(super) const NETWORK_QUEUES: ModuleDef =
    freebsd_module("net.isr", "net_isr", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
