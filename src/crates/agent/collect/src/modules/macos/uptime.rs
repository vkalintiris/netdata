// SPDX-License-Identifier: GPL-3.0-or-later
//! The time since the machine started, with the time that it slept.

use nd_sys::since_boot;

use super::{sampled, sysctl_module};
use crate::{ChartDef, Env, Failure, Module, ModuleDef, Start, Switch, common::UPTIME};

pub(super) const MODULE: ModuleDef = sysctl_module(Start::Module(start));

/// The chart of the other systems, with an option that only macOS has.
static CHARTS: [ChartDef<i64>; 1] = [ChartDef {
    switch: Switch::YesNo("system uptime", true),
    ..UPTIME[0]
}];

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS, || {
        Ok(i64::try_from(since_boot().as_millis()).unwrap_or(i64::MAX))
    })
}
