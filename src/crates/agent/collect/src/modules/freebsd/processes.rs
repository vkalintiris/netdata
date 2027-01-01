// SPDX-License-Identifier: GPL-3.0-or-later
//! The load, processes, system calls and context switches.

use std::slice::from_ref;

use nd_sys::freebsd::memory::{VmTotal, counter, load_average, vmtotal};

use super::{freebsd_module, sampled};
use crate::{
    ChartDef, Charts, Cx, Dim, Env, Factor, Failure, Instance, Module, ModuleDef, Start, Switch,
    Value,
    common::{
        ACTIVE_PROCESSES, ActiveProcesses, FORKS as FORKS_CHART, LOAD as LOAD_CHART, PROCESSES,
        Processes,
    },
    dim, sys,
};

pub(super) const LOAD: ModuleDef =
    freebsd_module("vm.loadavg", "loadavg", Start::Module(start_load));
pub(super) const TOTALS: ModuleDef =
    freebsd_module("vm.vmtotal", "vmtotal", Start::Module(start_totals));
pub(super) const FORKS: ModuleDef =
    freebsd_module("vm.stats.vm.v_forks", "forks", Start::Module(start_forks));
pub(super) const SYSTEM_CALLS: ModuleDef = freebsd_module(
    "vm.stats.sys.v_syscall",
    "syscalls",
    Start::Module(start_system_calls),
);
pub(super) const CONTEXT_SWITCHES: ModuleDef = freebsd_module(
    "vm.stats.sys.v_swtch",
    "context_swtch",
    Start::Module(start_context_switches),
);

fn start_load(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &LOAD_CHART, load_average)
}

/// The threads that are runnable or wait, but not those that are stopped.
fn active(total: &VmTotal) -> u64 {
    [
        total.runnable,
        total.disk_wait,
        total.page_wait,
        total.sleeping,
        total.swapped,
    ]
    .into_iter()
    .map(u64::from)
    .sum()
}

#[derive(Clone, Copy)]
struct Real {
    page_size: i32,
    pages: u64,
}

static REAL_MEMORY: [ChartDef<Real>; 1] = [ChartDef {
    type_id: "mem",
    id: "real",
    family: "system",
    title: "Total Real Memory In Use",
    units: "MiB",
    priority: 1030,
    switch: Switch::YesNo("real memory", true),
    dims: &[Dim {
        multiplier: Factor::Of(|r: &Real| r.page_size),
        ..dim("used")
            .scale(1, 1024 * 1024)
            .absolute(|r: &Real| Value::from(r.pages))
    }],
    ..ChartDef::AREA
}];

struct Totals {
    page_size: i32,
    active: Charts<ActiveProcesses>,
    processes: Charts<Processes>,
    real: Charts<Real>,
}

fn start_totals(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let active = env.table(&ACTIVE_PROCESSES);
    let processes = env.table(from_ref(&PROCESSES[2]));
    let real = env.table(&REAL_MEMORY);
    if active.is_all_off() && processes.is_all_off() && real.is_all_off() {
        return Err(Failure::disable("all its charts are switched off"));
    }
    vmtotal().map_err(Failure::disable)?;
    Ok(Box::new(Totals {
        page_size: i32::try_from(sys::page_size()).unwrap_or(4096),
        active: active.charts(Instance::default()),
        processes: processes.charts(Instance::default()),
        real: real.charts(Instance::default()),
    }))
}

impl Module for Totals {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let total = vmtotal()?;
        let all = ActiveProcesses {
            active: active(&total),
            pid_max: None,
        };
        self.active.update(cx, &all);
        let processes = Processes {
            running: total.runnable.into(),
            blocked: Some(u64::from(total.disk_wait) + u64::from(total.page_wait)),
            ..Processes::default()
        };
        self.processes.update(cx, &processes);
        let real = Real {
            page_size: self.page_size,
            pages: total.resident_pages,
        };
        self.real.update(cx, &real);
        Ok(())
    }
}

fn start_forks(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &FORKS_CHART, || counter(c"vm.stats.vm.v_forks"))
}

static CALLS: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "system",
    id: "syscalls",
    family: "processes",
    title: "System calls",
    units: "calls/s",
    priority: 780,
    dims: &[dim("calls").incremental(|n: &u64| Value::from(*n))],
    ..ChartDef::LINE
}];

fn start_system_calls(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CALLS, || counter(c"vm.stats.sys.v_syscall"))
}

fn start_context_switches(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, from_ref(&PROCESSES[1]), || {
        Ok(Processes {
            context_switches: counter(c"vm.stats.sys.v_swtch")?,
            ..Processes::default()
        })
    })
}
