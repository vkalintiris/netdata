// SPDX-License-Identifier: GPL-3.0-or-later
//! The use of the processors, all together.

use nd_sys::macos::statistics::{CpuTicks, cpu_ticks};

use super::{mach_module, sampled};
use crate::{ChartDef, Env, Failure, Module, ModuleDef, Start, Switch, dim};

pub(super) const MODULE: ModuleDef = mach_module(Start::Module(start));

static CHARTS: [ChartDef<CpuTicks>; 1] = [ChartDef {
    type_id: "system",
    id: "cpu",
    family: "cpu",
    title: "Total CPU utilization",
    units: "percentage",
    priority: 100,
    switch: Switch::YesNo("cpu utilization", true),
    dims: &[
        dim("user").percent_of_incremental(|t: &CpuTicks| t.user.into()),
        dim("nice").percent_of_incremental(|t: &CpuTicks| t.nice.into()),
        dim("system").percent_of_incremental(|t: &CpuTicks| t.system.into()),
        dim("idle")
            .hidden()
            .percent_of_incremental(|t: &CpuTicks| t.idle.into()),
    ],
    ..ChartDef::STACKED
}];

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS, cpu_ticks)
}
