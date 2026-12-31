// SPDX-License-Identifier: GPL-3.0-or-later
//! Interrupts of devices and of software, and the queues of the network.

use std::io;
use std::slice::from_ref;

use nd_base::Algorithm;
use nd_sys::freebsd::{
    memory::{NetisrWork, NetisrWorkstream, counter, netisr_work, netisr_workstreams, processors},
    sysctl,
};

use super::{freebsd_module, sampled};
use crate::{
    ChartDef, Charts, Cx, Devices, Dim, DimensionSpec, DynChart, DynDim, Env, Failure, Instance,
    Module, ModuleDef, Start, Switch, Table, Value,
    common::{PROCESSES, Processes},
    dim,
};

pub(super) const BY_SOURCE: ModuleDef =
    freebsd_module("hw.intrcnt", "hw_intr", Start::Module(start_sources));
pub(super) const DEVICE: ModuleDef = freebsd_module(
    "vm.stats.sys.v_intr",
    "dev_intr",
    Start::Module(start_device),
);
pub(super) const SOFTWARE: ModuleDef = freebsd_module(
    "vm.stats.sys.v_soft",
    "soft_intr",
    Start::Module(start_software),
);
pub(super) const NETWORK_QUEUES: ModuleDef =
    freebsd_module("net.isr", "net_isr", Start::Module(start_queues));

static BY_NAME: ChartDef<()> = ChartDef {
    type_id: "system",
    id: "interrupts",
    family: "interrupts",
    title: "System interrupts",
    units: "interrupts/s",
    priority: 1000,
    ..ChartDef::STACKED
};

/// The sources that have counted something, with their counters. `names` is `hw.intrnames`: names of one width, which
/// the kernel pads with blanks, each ending in zero; an unused place is all zeros. The blanks are part of the names that
/// users have stored data under. Sources of one name are added up.
fn sources<'a>(names: &'a [u8], counts: &[u64]) -> Vec<(std::borrow::Cow<'a, str>, u64)> {
    let mut sources: Vec<(std::borrow::Cow<'a, str>, u64)> = Vec::new();
    // the first name is never empty
    let Some(end) = names.iter().position(|byte| *byte == 0) else {
        return sources;
    };
    for (place, &count) in names.chunks_exact(end + 1).zip(counts) {
        let name = place.split(|byte| *byte == 0).next().unwrap_or_default();
        if count == 0 || name.is_empty() {
            continue;
        }
        let name = String::from_utf8_lossy(name);
        match sources.iter_mut().find(|(known, _)| *known == name) {
            Some((_, sum)) => *sum = sum.wrapping_add(count),
            None => sources.push((name, count)),
        }
    }
    sources
}

struct Sources {
    total: Charts<Processes>,
    by_name: DynChart,
}

fn start_sources(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sysctl::numbers(c"hw.intrcnt").map_err(Failure::disable)?;
    sysctl::bytes(c"hw.intrnames").map_err(Failure::disable)?;
    Ok(Box::new(Sources {
        total: env
            .table(from_ref(&PROCESSES[0]))
            .charts(Instance::default()),
        by_name: env.dynamic(&BY_NAME).chart(Instance::default()),
    }))
}

impl Module for Sources {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let counts = sysctl::numbers(c"hw.intrcnt")?;
        let names = sysctl::bytes(c"hw.intrnames")?;
        let total = Processes {
            interrupts: counts.iter().copied().fold(0, u64::wrapping_add),
            ..Processes::default()
        };
        self.total.update(cx, &total);
        let sources = sources(&names, &counts);
        let dims = sources.iter().map(|(name, count)| DynDim {
            spec: DimensionSpec {
                id: name,
                name: "",
                algorithm: Algorithm::Incremental,
                multiplier: 1,
                divisor: 1,
                hidden: false,
            },
            value: Value::from(*count),
        });
        self.by_name.update(cx, dims);
        Ok(())
    }
}

const COUNTED: &[Dim<u64>] = &[dim("interrupts").incremental(|n: &u64| Value::from(*n))];

static DEVICE_CHART: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "system",
    id: "dev_intr",
    family: "interrupts",
    title: "Device Interrupts",
    units: "interrupts/s",
    priority: 1000,
    dims: COUNTED,
    ..ChartDef::LINE
}];

static SOFTWARE_CHART: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "system",
    id: "soft_intr",
    family: "interrupts",
    title: "Software Interrupts",
    units: "interrupts/s",
    priority: 1100,
    dims: COUNTED,
    ..ChartDef::LINE
}];

fn start_device(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &DEVICE_CHART, || counter(c"vm.stats.sys.v_intr"))
}

fn start_software(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &SOFTWARE_CHART, || counter(c"vm.stats.sys.v_soft"))
}

/// The counters of the queues of one processor, or of all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Netisr {
    dispatched: u64,
    hybrid_dispatched: u64,
    drops: u64,
    queued: u64,
}

impl Netisr {
    fn add(&mut self, work: &NetisrWork) {
        self.dispatched = self.dispatched.wrapping_add(work.dispatched);
        self.hybrid_dispatched = self.hybrid_dispatched.wrapping_add(work.hybrid_dispatched);
        self.drops = self.drops.wrapping_add(work.queue_drops);
        self.queued = self.queued.wrapping_add(work.queued);
    }
}

/// The sum of all, and of each processor by its number. A processor without a workstream has zeros.
fn add_up(
    streams: &[NetisrWorkstream],
    work: &[NetisrWork],
    processors: usize,
) -> (Netisr, Vec<Netisr>) {
    let mut total = Netisr::default();
    let mut by_cpu = vec![Netisr::default(); processors];
    for one in work {
        let stream = streams.iter().find(|stream| stream.id == one.workstream);
        let Some(stream) = stream else { continue };
        total.add(one);
        if let Some(sum) = by_cpu.get_mut(stream.cpu as usize) {
            sum.add(one);
        }
    }
    (total, by_cpu)
}

const QUEUES: &[Dim<Netisr>] = &[
    dim("dispatched").incremental(|n: &Netisr| n.dispatched.into()),
    dim("hybrid_dispatched").incremental(|n: &Netisr| n.hybrid_dispatched.into()),
    dim("qdrops").incremental(|n: &Netisr| n.drops.into()),
    dim("queued").incremental(|n: &Netisr| n.queued.into()),
];

static SYSTEM_QUEUES: [ChartDef<Netisr>; 1] = [ChartDef {
    type_id: "system",
    id: "softnet_stat",
    family: "softnet_stat",
    title: "System softnet_stat",
    units: "events/s",
    priority: 955,
    switch: Switch::YesNo("netisr", true),
    dims: QUEUES,
    ..ChartDef::LINE
}];

/// The number of the processor is added to the priority.
static CPU_QUEUES: [ChartDef<Netisr>; 1] = [ChartDef {
    type_id: "cpu",
    id: "{}_softnet_stat",
    context: "cpu.softnet_stat",
    family: "softnet_stat",
    title: "Per CPU netisr statistics",
    units: "events/s",
    priority: 4101,
    switch: Switch::YesNo("netisr per core", true),
    dims: QUEUES,
    ..ChartDef::LINE
}];

struct Queues {
    system: Charts<Netisr>,
    per_core: Table<Netisr>,
    cores: Devices<usize, Charts<Netisr>>,
}

fn start_queues(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let system = env.table(&SYSTEM_QUEUES);
    let per_core = env.table(&CPU_QUEUES);
    if system.is_all_off() && per_core.is_all_off() {
        return Err(Failure::disable("all its charts are switched off"));
    }
    netisr_workstreams().map_err(Failure::disable)?;
    netisr_work().map_err(Failure::disable)?;
    Ok(Box::new(Queues {
        system: system.charts(Instance::default()),
        per_core,
        cores: Devices::default(),
    }))
}

impl Module for Queues {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            system,
            per_core,
            cores,
        } = self;
        cores.scan(|cores| -> io::Result<()> {
            let processors = processors()?;
            let (total, by_cpu) = add_up(&netisr_workstreams()?, &netisr_work()?, processors.len());
            system.update(cx, &total);
            if per_core.is_all_off() {
                return Ok(());
            }
            for (cpu, (times, queues)) in processors.iter().zip(&by_cpu).enumerate() {
                if times.is_some() {
                    let new = || {
                        let instance = Instance::new(format!("cpu{cpu}"));
                        per_core.charts(instance.priority(i32::try_from(cpu).unwrap_or(0)))
                    };
                    cores.visit(&cpu, new).update(cx, queues);
                }
            }
            Ok(())
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_keep_their_blanks_and_places() {
        let names = b"???    \0\
                      irq1: a\0\
                      \0\0\0\0\0\0\0\0\
                      cpu0:t \0\
                      cpu0:t \0";
        let found = sources(names, &[0, 5, 7, 2, 3]);
        let found: Vec<_> = found.iter().map(|(n, c)| (n.as_ref(), *c)).collect();
        assert_eq!(found, [("irq1: a", 5), ("cpu0:t ", 5)]);
        assert!(sources(b"", &[1]).is_empty());
    }

    #[test]
    fn queues_add_up_by_processor() {
        let stream = |id, cpu| NetisrWorkstream {
            id,
            cpu,
            ..NetisrWorkstream::default()
        };
        let work = |workstream, queued| NetisrWork {
            workstream,
            queued,
            dispatched: 1,
            ..NetisrWork::default()
        };
        let streams = [stream(0, 0), stream(1, 2)];
        let (total, by_cpu) = add_up(&streams, &[work(0, 3), work(1, 4), work(1, 5)], 3);
        assert_eq!((total.queued, total.dispatched), (12, 3));
        let queued: Vec<_> = by_cpu.iter().map(|n| n.queued).collect();
        assert_eq!(queued, [3, 0, 9]);
    }
}
