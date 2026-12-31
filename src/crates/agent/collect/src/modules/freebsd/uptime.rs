// SPDX-License-Identifier: GPL-3.0-or-later
//! The time since the machine started.

use nd_sys::since_boot;

use super::{freebsd_module, sampled};
use crate::{Env, Failure, Module, ModuleDef, Start, common::UPTIME};

pub(super) const MODULE: ModuleDef = freebsd_module("uptime", "uptime", Start::Module(start));

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &UPTIME, || {
        Ok(i64::try_from(since_boot().as_millis()).unwrap_or(i64::MAX))
    })
}
