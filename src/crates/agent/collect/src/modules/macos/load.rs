// SPDX-License-Identifier: GPL-3.0-or-later
//! The load of the machine.

use nd_sys::macos::statistics::load_average;

use super::{sampled, sysctl_module};
use crate::{Env, Failure, Module, ModuleDef, Start, common::LOAD};

pub(super) const MODULE: ModuleDef = sysctl_module(Start::Module(start));

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &LOAD, load_average)
}
