// SPDX-License-Identifier: GPL-3.0-or-later
//! The load, processes, system calls and context switches.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const LOAD: ModuleDef = freebsd_module("vm.loadavg", "loadavg", Start::Module(start));
pub(super) const TOTALS: ModuleDef = freebsd_module("vm.vmtotal", "vmtotal", Start::Module(start));
pub(super) const FORKS: ModuleDef =
    freebsd_module("vm.stats.vm.v_forks", "forks", Start::Module(start));
pub(super) const SYSTEM_CALLS: ModuleDef =
    freebsd_module("vm.stats.sys.v_syscall", "syscalls", Start::Module(start));
pub(super) const CONTEXT_SWITCHES: ModuleDef = freebsd_module(
    "vm.stats.sys.v_swtch",
    "context_swtch",
    Start::Module(start),
);

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
