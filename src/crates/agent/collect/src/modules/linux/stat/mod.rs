// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/stat`: the time of the CPUs, what the system did with processes, and what `/sys` says about each core.

mod cpuidle;
mod sensors;

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Dim, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators,
    Start, Switch, Table, Value,
    common::{PROCESSES, Processes},
    dim, number,
};

use cpuidle::Cpuidle;
use sensors::Sensors;

pub(super) const MODULE: ModuleDef = proc_module("/proc/stat", "stat", Start::Module(start));

/// A `:` separates words as white space does.
const COLON: Separators = Separators::new(":");

/// The counters of a `cpu` line, in the order of the dimensions.
#[derive(Clone, Copy, Debug, Default)]
struct Cpu {
    guest_nice: u64,
    guest: u64,
    steal: u64,
    softirq: u64,
    irq: u64,
    user: u64,
    system: u64,
    nice: u64,
    iowait: u64,
    idle: u64,
}

impl Cpu {
    /// The words after the first. The kernel counts the time of guests in that of users too.
    fn parse<'a>(mut words: impl Iterator<Item = &'a str>) -> Option<Self> {
        let mut read = [0; 10];
        for (at, value) in read.iter_mut().enumerate() {
            match words.next() {
                Some(word) => *value = number(word),
                None if at >= 8 => {}
                None => return None,
            }
        }
        let [
            user,
            nice,
            system,
            idle,
            iowait,
            irq,
            softirq,
            steal,
            guest,
            guest_nice,
        ] = read;
        Some(Self {
            guest_nice,
            guest,
            steal,
            softirq,
            irq,
            user: user.wrapping_sub(guest),
            system,
            nice: nice.wrapping_sub(guest_nice),
            iowait,
            idle,
        })
    }
}

static DIMS: &[Dim<Cpu>] = &[
    dim("guest_nice").percent_of_incremental(|c: &Cpu| c.guest_nice.into()),
    dim("guest").percent_of_incremental(|c: &Cpu| c.guest.into()),
    dim("steal").percent_of_incremental(|c: &Cpu| c.steal.into()),
    dim("softirq").percent_of_incremental(|c: &Cpu| c.softirq.into()),
    dim("irq").percent_of_incremental(|c: &Cpu| c.irq.into()),
    dim("user").percent_of_incremental(|c: &Cpu| c.user.into()),
    dim("system").percent_of_incremental(|c: &Cpu| c.system.into()),
    dim("nice").percent_of_incremental(|c: &Cpu| c.nice.into()),
    dim("iowait").percent_of_incremental(|c: &Cpu| c.iowait.into()),
    dim("idle")
        .hidden()
        .percent_of_incremental(|c: &Cpu| c.idle.into()),
];

static TOTAL: [ChartDef<Cpu>; 1] = [ChartDef {
    type_id: "system",
    id: "cpu",
    family: "cpu",
    title: "Total CPU utilization",
    units: "percentage",
    priority: 100,
    switch: Switch::YesNo("cpu utilization", true),
    dims: DIMS,
    ..ChartDef::STACKED
}];

static PER_CORE: [ChartDef<Cpu>; 1] = [ChartDef {
    type_id: "cpu",
    id: "{}",
    context: "cpu.cpu",
    family: "utilization",
    title: "Core utilization",
    units: "percentage",
    priority: 1000,
    switch: Switch::YesNo("per cpu core utilization", false),
    dims: DIMS,
    ..ChartDef::STACKED
}];

static FORKS: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "system",
    id: "forks",
    family: "processes",
    title: "Started Processes",
    units: "processes/s",
    priority: 700,
    switch: Switch::YesNo("processes started", true),
    dims: &[dim("started").incremental(|n| Value::from(*n))],
    ..ChartDef::LINE
}];

struct Stat {
    file: KeptFile,
    total: Charts<Cpu>,
    processes: Charts<Processes>,
    forks: Charts<u64>,
    per_core: Table<Cpu>,
    /// By the number of the core; made when the core is seen first.
    cores: Vec<Option<Charts<Cpu>>>,
    sensors: Sensors,
    cpuidle: Cpuidle,
    /// One more than the highest number of a core.
    processors: usize,
}

/// The cores that the kernel counts when the daemon starts.
fn count_cores(text: &str) -> usize {
    let is_core = |line: &&str| {
        line.strip_prefix("cpu")
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    text.lines().filter(is_core).count().max(1)
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let total = env.table(&TOTAL).charts(Instance::default());
    let per_core = env.table(&PER_CORE);
    let processes = env.table(&PROCESSES).charts(Instance::default());
    let forks = env.table(&FORKS).charts(Instance::default());

    let mut file = KeptFile::open(env.path("filename to monitor", "/proc/stat"))?;
    let cores = count_cores(file.read()?);
    Ok(Box::new(Stat {
        sensors: Sensors::new(env, cores),
        cpuidle: Cpuidle::new(env, cores),
        file,
        total,
        processes,
        forks,
        per_core,
        cores: Vec::new(),
        processors: cores,
    }))
}

impl Module for Stat {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            file,
            total,
            processes,
            forks,
            per_core,
            cores,
            sensors,
            cpuidle,
            processors,
        } = self;
        let mut system = Processes::default();
        let mut started = 0;
        let first = |slot: &mut u64, word: Option<&str>| {
            if *slot == 0 {
                *slot = word.map_or(0, number);
            }
        };

        for line in file.read()?.lines() {
            let mut words = COLON.words(line);
            let Some(key) = words.next() else { continue };
            if let Some(core) = key.strip_prefix("cpu") {
                let Some(cpu) = Cpu::parse(words) else {
                    continue;
                };
                if core.is_empty() {
                    total.update(cx, &cpu);
                    continue;
                }
                let core = usize::try_from(number(core)).unwrap_or(usize::MAX);
                // more than any kernel has; a guard against a file that is not one of the kernel
                if core >= 1 << 16 {
                    continue;
                }
                *processors = core + 1;
                sensors.see(core, key);
                if per_core.is_all_off() {
                    continue;
                }
                if core >= cores.len() {
                    cores.resize_with(core + 1, || None);
                }
                if let Some(slot) = cores.get_mut(core) {
                    let charts = slot.get_or_insert_with(|| {
                        let priority = i32::try_from(core + 1).unwrap_or(0);
                        per_core.charts(Instance::new(key).priority(priority).label("cpu", key))
                    });
                    charts.update(cx, &cpu);
                }
                continue;
            }
            match key {
                "intr" => system.interrupts = words.next().map_or(0, number),
                "ctxt" => system.context_switches = words.next().map_or(0, number),
                "processes" => first(&mut started, words.next()),
                "procs_running" => first(&mut system.running, words.next()),
                "procs_blocked" => first(&mut system.blocked, words.next()),
                _ => {}
            }
        }

        forks.update(cx, &started);
        processes.update(cx, &system);
        sensors.collect(cx);
        cpuidle.collect(cx);
        cx.sink
            .host_variable("active_processors", *processors as f64);
        Ok(())
    }
}
