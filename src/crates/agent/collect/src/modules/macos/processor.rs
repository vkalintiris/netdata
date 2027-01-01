// SPDX-License-Identifier: GPL-3.0-or-later
//! The use of the processors, all together.

use std::io;

use nd_sys::macos::statistics::{CpuTicks, cpu_ticks};

use super::mach_module;
use crate::{ChartDef, Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start, Switch, dim};

pub(super) const MODULE: ModuleDef = mach_module(Start::Module(start));

/// The ticks since the module started, in 64 bits.
#[derive(Clone, Copy, Debug, Default)]
struct Ticks {
    user: u64,
    nice: u64,
    system: u64,
    idle: u64,
}

static CHARTS: [ChartDef<Ticks>; 1] = [ChartDef {
    type_id: "system",
    id: "cpu",
    family: "cpu",
    title: "Total CPU utilization",
    units: "percentage",
    priority: 100,
    switch: Switch::YesNo("cpu utilization", true),
    dims: &[
        dim("user").percent_of_incremental(|t: &Ticks| t.user.into()),
        dim("nice").percent_of_incremental(|t: &Ticks| t.nice.into()),
        dim("system").percent_of_incremental(|t: &Ticks| t.system.into()),
        dim("idle")
            .hidden()
            .percent_of_incremental(|t: &Ticks| t.idle.into()),
    ],
    ..ChartDef::STACKED
}];

/// Adds what a counter of the kernel grew. It has 32 bits and wraps after weeks, which the percentages of a row would
/// take for a reset: idle would count nothing, and the chart would show a busy machine. A step back is not a wrap.
fn grow(total: &mut u64, last: &mut u32, now: u32) {
    let grown = now.wrapping_sub(*last);
    if grown <= u32::MAX / 2 {
        *total += u64::from(grown);
        *last = now;
    }
}

struct Processor<S> {
    source: S,
    charts: Charts<Ticks>,
    last: CpuTicks,
    ticks: Ticks,
}

impl<S: FnMut() -> io::Result<CpuTicks> + Send> Module for Processor<S> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let now = (self.source)()?;
        let Self { last, ticks, .. } = self;
        grow(&mut ticks.user, &mut last.user, now.user);
        grow(&mut ticks.nice, &mut last.nice, now.nice);
        grow(&mut ticks.system, &mut last.system, now.system);
        grow(&mut ticks.idle, &mut last.idle, now.idle);
        self.charts.update(cx, &self.ticks);
        Ok(())
    }
}

fn module(
    env: &Env,
    mut source: impl FnMut() -> io::Result<CpuTicks> + Send + 'static,
) -> Result<Box<dyn Module>, Failure> {
    let table = env.table(&CHARTS);
    if table.is_all_off() {
        return Err(Failure::disable("all its charts are switched off"));
    }
    let last = source().map_err(Failure::disable)?;
    Ok(Box::new(Processor {
        source,
        charts: table.charts(Instance::default()),
        last,
        ticks: Ticks::default(),
    }))
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    module(env, cpu_ticks)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::Rig;

    #[test]
    fn ticks_go_on_when_the_kernel_wraps_and_not_when_it_steps_back() {
        let ticks = |user, idle| {
            Ok(CpuTicks {
                user,
                idle,
                ..CpuTicks::default()
            })
        };
        // at the start, a plain step, a wrap of idle, a step back, and past it again
        let mut answers = [
            ticks(10, u32::MAX - 20),
            ticks(11, u32::MAX - 5),
            ticks(12, 10),
            ticks(13, 7),
            ticks(14, 12),
        ]
        .into_iter();
        let start = |env: &Env| module(env, move || answers.next().expect("an answer"));
        let mut rig = Rig::start_with(&MODULE, Path::new(""), [], start).unwrap();
        let mut seen = Vec::new();
        for _ in 0..4 {
            rig.after(1).unwrap();
            let cpu = rig.recorder.chart("system.cpu").unwrap();
            seen.push((cpu.value("user").unwrap(), cpu.value("idle").unwrap()));
        }
        assert_eq!(seen, [(1, 15), (2, 31), (3, 31), (4, 33)]);
    }
}
