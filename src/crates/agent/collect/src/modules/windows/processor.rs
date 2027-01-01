// SPDX-License-Identifier: GPL-3.0-or-later
//! The time of the processors, all together and one by one, and their interrupts.
//!
//! Windows names a processor by its node of memory and its place in it (`1,0`). The charts have the number that it has
//! among all: those of the groups of processors before its own, and its bit in the group.

use std::collections::HashMap;

use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{
    ChartDef, Charts, Cx, Devices, Dim, Failure, Instance, Module, Table,
    common::{PROCESSES, Processes},
    dim,
};

pub(super) const MODULE: ModuleDef = windows_module::<Processor>("PerflibProcessor");

const COUNTERS: &[&str] = &[
    "% Interrupt Time",
    "% User Time",
    "% Privileged Time",
    "% DPC Time",
    "% Idle Time",
    "Interrupts/sec",
];

static BY_NODE: Object = Object {
    name: "Processor Information",
    counters: COUNTERS,
};

/// Where the counters by node are damaged: these instances are the numbers themselves.
static BY_NUMBER: Object = Object {
    name: "Processor",
    counters: COUNTERS,
};

/// The time that a processor spent, in units of 100 ns.
#[derive(Clone, Copy)]
struct Times {
    irq: u64,
    user: u64,
    system: u64,
    dpc: u64,
    idle: u64,
}

impl Times {
    /// None unless all are there: the dimensions are shares of their sum, so the others would fill the place of one.
    fn of(row: &Row) -> Option<Self> {
        let read = |counter| Some(row.sample(counter)?.value);
        let irq = read("% Interrupt Time")?;
        let dpc = read("% DPC Time")?;
        Some(Self {
            irq,
            user: read("% User Time")?,
            // Windows counts interrupts and deferred calls as privileged time too
            system: read("% Privileged Time")?.saturating_sub(irq.saturating_add(dpc)),
            dpc,
            idle: read("% Idle Time")?,
        })
    }
}

static DIMS: &[Dim<Times>] = &[
    dim("interrupts")
        .named("irq")
        .percent_of_incremental(|t: &Times| t.irq.into()),
    dim("user").percent_of_incremental(|t: &Times| t.user.into()),
    dim("privileged")
        .named("system")
        .percent_of_incremental(|t: &Times| t.system.into()),
    dim("dpc").percent_of_incremental(|t: &Times| t.dpc.into()),
    dim("idle")
        .hidden()
        .percent_of_incremental(|t: &Times| t.idle.into()),
];

static TOTAL: [ChartDef<Times>; 1] = [ChartDef {
    type_id: "system",
    id: "cpu",
    family: "cpu",
    title: "Total CPU Utilization",
    units: "percentage",
    priority: 100,
    dims: DIMS,
    ..ChartDef::STACKED
}];

static PER_PROCESSOR: [ChartDef<Times>; 1] = [ChartDef {
    type_id: "cpu",
    id: "{}",
    context: "cpu.cpu",
    family: "utilization",
    title: "Core Utilization",
    units: "percentage",
    priority: 1000,
    dims: DIMS,
    ..ChartDef::STACKED
}];

/// The groups of processors and the nodes of memory of the machine.
#[derive(Clone, Default)]
struct Topology {
    /// The active processors of each group, a bit for each.
    groups: Vec<u64>,
    /// The number of a node, and its processors: a group and bits of it.
    nodes: Vec<(u32, Vec<(u16, u64)>)>,
}

impl Topology {
    /// The number of each processor, by its node and its place in the node. None when a node names an unknown group.
    fn numbers(&self) -> Option<HashMap<(u32, u32), u32>> {
        // a group takes the numbers up to its highest active processor
        let mut first = Vec::new();
        let mut next = 0;
        for mask in &self.groups {
            first.push(next);
            next += u64::BITS - mask.leading_zeros();
        }
        let mut numbers = HashMap::new();
        let mut places: HashMap<u32, u32> = HashMap::new();
        for (node, masks) in &self.nodes {
            for (group, mask) in masks {
                let first = first.get(usize::from(*group))?;
                for bit in (0..u64::BITS).filter(|bit| mask & (1 << bit) != 0) {
                    let place = places.entry(*node).or_default();
                    numbers.insert((*node, *place), first + bit);
                    *place += 1;
                }
            }
        }
        Some(numbers)
    }
}

#[cfg(windows)]
fn topology_of_this_machine() -> Option<Topology> {
    let topology = nd_sys::windows::processor_topology()?;
    let nodes = topology.nodes.into_iter();
    Some(Topology {
        groups: topology.groups,
        nodes: nodes.map(|node| (node.number, node.masks)).collect(),
    })
}

/// A test gives its own.
#[cfg(not(windows))]
fn topology_of_this_machine() -> Option<Topology> {
    None
}

/// The node and the place in `1,0`. None for the sums, `1,_Total`.
fn node_and_place(name: &str) -> Option<(u32, u32)> {
    let (node, place) = name.split_once(',')?;
    Some((node.parse().ok()?, place.parse().ok()?))
}

struct Processor {
    by_node: (Query, Reader),
    by_number: (Query, Reader),
    topology: fn() -> Option<Topology>,
    numbers: HashMap<(u32, u32), u32>,
    is_unmapped: bool,
    interrupts: Charts<Processes>,
    total: Charts<Times>,
    per_processor: Table<Times>,
    processors: Devices<u32, Charts<Times>>,
}

impl Processor {
    fn new(env: &Env, topology: fn() -> Option<Topology>) -> Self {
        let perflib = &env.shared().perflib;
        let of = |object: &'static Object| (perflib.query(&[object]), Reader::new(object));
        let [interrupts, ..] = &PROCESSES;
        Self {
            by_node: of(&BY_NODE),
            by_number: of(&BY_NUMBER),
            topology,
            numbers: HashMap::new(),
            is_unmapped: false,
            interrupts: env
                .table(std::slice::from_ref(interrupts))
                .charts(Instance::default()),
            total: env.table(&TOTAL).charts(Instance::default()),
            per_processor: env.table(&PER_PROCESSOR),
            processors: Devices::default(),
        }
    }
}

impl Collector for Processor {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self::new(env, topology_of_this_machine)))
    }
}

impl Module for Processor {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            by_node: (query, reader),
            by_number: (other_query, other_reader),
            topology,
            numbers,
            is_unmapped,
            interrupts,
            total,
            per_processor,
            processors,
        } = self;
        let snapshot = query.read(cx.tick.uptime)?;
        let mut rows = reader.read(&snapshot)?;
        let has_nodes = rows.is_some();
        let other;
        if !has_nodes {
            other = other_query.read(cx.tick.uptime)?;
            rows = other_reader.read(&other)?;
        }
        // without the objects the charts stay and get a gap
        let Some(rows) = rows else { return Ok(()) };

        // processors can be added to a running machine
        let is_unknown =
            |row: &Row| node_and_place(row.name()).is_some_and(|at| !numbers.contains_key(&at));
        if has_nodes && rows.iter().any(is_unknown) {
            *numbers = topology().and_then(|t| t.numbers()).unwrap_or_default();
        }

        let mut count = 0u32;
        let mut has_total = false;
        processors.scan(|processors| {
            for row in rows {
                if row.is_total() {
                    has_total = true;
                    if row.is_new() {
                        total.restart_rates();
                    }
                    if let Some(times) = Times::of(row) {
                        total.update(cx, &times);
                    }
                    if let Some(sample) = row.sample("Interrupts/sec") {
                        let all = Processes {
                            interrupts: sample.value,
                            ..Processes::default()
                        };
                        interrupts.update(cx, &all);
                    }
                    continue;
                }
                if row.name().ends_with("_Total") {
                    continue;
                }
                let number = if has_nodes {
                    node_and_place(row.name()).and_then(|at| numbers.get(&at).copied())
                } else {
                    row.name().parse().ok()
                };
                let Some(number) = number else {
                    if !std::mem::replace(is_unmapped, true) {
                        tracing::error!(
                            "Windows does not tell which processor is '{}'",
                            row.name()
                        );
                    }
                    continue;
                };
                count += 1;
                let charts = processors.visit(&number, || {
                    let id = format!("cpu{number}");
                    per_processor.charts(Instance::new(id.clone()).label("cpu", id))
                });
                if row.is_new() {
                    charts.restart_rates();
                }
                if let Some(times) = Times::of(row) {
                    charts.update(cx, &times);
                }
            }
            Ok::<_, Failure>(())
        })?;

        // alerts scale the load by it
        if has_total {
            cx.sink.host_variable("active_processors", count.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::{Algorithm, perf::FakeObject};

    use super::*;
    use crate::modules::windows::Rig;

    /// Two groups with holes; node 1 has one processor in each.
    fn two_groups() -> Option<Topology> {
        Some(Topology {
            groups: vec![0b1010, 0b0011],
            nodes: vec![(0, vec![(0, 0b0010)]), (1, vec![(0, 0b1000), (1, 0b0010)])],
        })
    }

    #[test]
    fn numbers_count_on_through_the_groups() {
        let numbers = two_groups().unwrap().numbers().unwrap();
        let mut numbers: Vec<_> = numbers.into_iter().collect();
        numbers.sort_unstable();
        // the second group starts after the highest processor of the first, bit 3
        assert_eq!(numbers, [((0, 0), 1), ((1, 0), 3), ((1, 1), 5)]);

        let unknown_group = Topology {
            groups: vec![1],
            nodes: vec![(0, vec![(1, 1)])],
        };
        assert!(unknown_group.numbers().is_none());
    }

    fn rig() -> Rig {
        Rig::start_with(&MODULE, Path::new(""), [], |env| {
            Ok(Box::new(Processor::new(env, two_groups)))
        })
        .unwrap()
    }

    /// Interrupt, user, privileged, DPC, idle, interrupts.
    const ROW: [u64; 6] = [1, 20, 30, 2, 50, 900];

    fn object(name: &str, instances: &[&str]) -> FakeObject {
        let object = FakeObject::new(name).counters(COUNTERS);
        instances
            .iter()
            .fold(object, |object, name| object.instance(name, &ROW))
    }

    #[test]
    fn charts_are_those_of_c_and_privileged_time_is_counted_once() {
        let mut rig = rig();
        let machine = &rig.setup.shared.machine;
        machine.set([object(
            "Processor Information",
            &["0,0", "1,0", "0,_Total", "1,1", "_Total"],
        )]);
        rig.collect().unwrap();

        assert_eq!(
            rig.recorder.live(),
            [
                "cpu.cpu1",
                "cpu.cpu3",
                "cpu.cpu5",
                "system.cpu",
                "system.intr"
            ]
        );
        assert_eq!(rig.recorder.host_variable("active_processors"), Some(3.0));

        let total = rig.recorder.chart("system.cpu").unwrap();
        assert_eq!((&*total.context, total.priority), ("system.cpu", 100));
        let dims: Vec<_> = total
            .dimensions
            .iter()
            .map(|d| (&*d.id, &*d.name, d.hidden, d.algorithm, d.value.unwrap()))
            .collect();
        let shares = Algorithm::PercentOfIncrementalRow;
        assert_eq!(
            dims,
            [
                ("interrupts", "irq", false, shares, 1),
                ("user", "user", false, shares, 20),
                ("privileged", "system", false, shares, 27),
                ("dpc", "dpc", false, shares, 2),
                ("idle", "idle", true, shares, 50),
            ]
        );
        let one = rig.recorder.chart("cpu.cpu3").unwrap();
        assert_eq!((&*one.context, one.priority), ("cpu.cpu", 1000));
        assert_eq!(one.label("cpu"), Some("cpu3"));
        let interrupts = rig.recorder.chart("system.intr").unwrap();
        assert_eq!(interrupts.value("interrupts"), Some(900));
    }

    #[test]
    fn a_processor_that_goes_ends_its_chart_and_a_missing_object_ends_none() {
        let mut rig = rig();
        let machine = rig.setup.shared.machine.clone();
        machine.set([object("Processor Information", &["0,0", "1,0", "_Total"])]);
        rig.collect().unwrap();

        machine.set([object("Processor Information", &["0,0", "_Total"])]);
        rig.after(1).unwrap();
        assert!(rig.recorder.chart("cpu.cpu3").unwrap().obsolete);

        machine.set([]);
        rig.after(1).unwrap();
        let one = rig.recorder.chart("cpu.cpu1").unwrap();
        assert_eq!((one.updates, one.obsolete), (2, false));
    }

    #[test]
    fn without_the_counters_by_node_the_other_object_is_read() {
        let mut rig = rig();
        let machine = &rig.setup.shared.machine;
        machine.set([object("Processor", &["0", "1", "_Total"])]);
        rig.collect().unwrap();
        assert_eq!(
            rig.recorder.live(),
            ["cpu.cpu0", "cpu.cpu1", "system.cpu", "system.intr"]
        );
    }

    #[test]
    fn a_missing_counter_of_the_time_leaves_no_share_to_the_others() {
        let mut rig = rig();
        let without_idle = FakeObject::new("Processor Information")
            .counters(&COUNTERS[..4])
            .instance("_Total", &ROW[..4]);
        rig.setup.shared.machine.set([without_idle]);
        rig.collect().unwrap();
        assert!(rig.recorder.live().is_empty());
    }
}
