// SPDX-License-Identifier: GPL-3.0-or-later
//! The cache of ZFS, and what it trims.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const ARC: ModuleDef =
    freebsd_module("kstat.zfs.misc.arcstats", "arcstats", Start::Module(start));
pub(super) const TRIM: ModuleDef =
    freebsd_module("kstat.zfs.misc.zio_trim", "trim", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
