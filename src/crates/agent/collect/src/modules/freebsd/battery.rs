// SPDX-License-Identifier: GPL-3.0-or-later
//! Batteries that ACPI knows.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const MODULE: ModuleDef =
    freebsd_module("hw.acpi.battery", "acpi_battery", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
