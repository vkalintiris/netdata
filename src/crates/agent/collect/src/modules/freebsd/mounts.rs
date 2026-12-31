// SPDX-License-Identifier: GPL-3.0-or-later
//! Space and inodes of the mounted file systems.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const MODULE: ModuleDef =
    freebsd_module("getmntinfo", "getmntinfo", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
