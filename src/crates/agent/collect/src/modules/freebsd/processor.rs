// SPDX-License-Identifier: GPL-3.0-or-later
//! The use of the processors, their temperature and their frequency.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const CP_TIME: ModuleDef =
    freebsd_module("kern.cp_time", "cp_time", Start::Module(start));
pub(super) const CP_TIMES: ModuleDef =
    freebsd_module("kern.cp_times", "cp_times", Start::Module(start));
pub(super) const TEMPERATURE: ModuleDef = freebsd_module(
    "dev.cpu.temperature",
    "cpu_temperature",
    Start::Module(start),
);
pub(super) const FREQUENCY: ModuleDef =
    freebsd_module("dev.cpu.0.freq", "cpu_frequency", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
