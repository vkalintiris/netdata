// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory and swap.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const RAM: ModuleDef = freebsd_module("system.ram", "system_ram", Start::Module(start));
pub(super) const SWAP: ModuleDef = freebsd_module("vm.swap_info", "swap", Start::Module(start));
pub(super) const SWAP_RESERVED: ModuleDef =
    freebsd_module("vm.swap_reserved", "swap_reserved", Start::Module(start));
pub(super) const SWAP_IO: ModuleDef =
    freebsd_module("vm.stats.vm.v_swappgs", "swap_io", Start::Module(start));
pub(super) const PAGE_FAULTS: ModuleDef =
    freebsd_module("vm.stats.vm.v_pgfaults", "pgfaults", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
