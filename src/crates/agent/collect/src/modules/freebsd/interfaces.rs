// SPDX-License-Identifier: GPL-3.0-or-later
//! Network interfaces, and the rows of the Function `network-interfaces`.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const MODULE: ModuleDef =
    freebsd_module("getifaddrs", "getifaddrs", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
