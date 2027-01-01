// SPDX-License-Identifier: GPL-3.0-or-later
//! How many processes and threads there are, and how the processors are shared among them.

use nd_collect_framework::perf::{Object, Row};

use super::{Collector, Env, ModuleDef, OneRow, windows_module};
use crate::{
    ChartDef, Charts, Cx, Failure, Instance, Module,
    common::{PROCESSES, Processes},
    dim,
};

pub(super) const MODULE: ModuleDef = windows_module::<System>("PerflibProcesses");

static SYSTEM: Object = Object {
    name: "System",
    counters: &[
        "Processes",
        "Context Switches/sec",
        "Threads",
        "Processor Queue Length",
    ],
};

static THREADS: [ChartDef<Row>; 2] = [
    ChartDef {
        type_id: "system",
        id: "threads",
        family: "processes",
        title: "Threads",
        units: "threads",
        priority: 8001,
        dims: &[dim("threads").absolute(|s: &Row| s.raw("Threads"))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "system",
        id: "processor_queue",
        context: "system.processor_queue_length",
        family: "system",
        title: "The number of threads in the processor queue.",
        units: "threads",
        priority: 801,
        dims: &[dim("threads").absolute(|s: &Row| s.raw("Processor Queue Length"))],
        ..ChartDef::LINE
    },
];

struct System {
    system: OneRow,
    context_switches: Charts<Processes>,
    processes: Charts<Processes>,
    threads: Charts<Row>,
}

impl Collector for System {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        // the interrupts come from the module of the processors
        let [_, context_switches, processes] = &PROCESSES;
        let one = |chart| {
            env.table(std::slice::from_ref(chart))
                .charts(Instance::default())
        };
        Ok(Box::new(Self {
            system: OneRow::new(env, &SYSTEM),
            context_switches: one(context_switches),
            processes: one(processes),
            threads: env.table(&THREADS).charts(Instance::default()),
        }))
    }
}

impl Module for System {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Some(system) = self.system.read(cx)? else {
            return Ok(());
        };
        if let Some(switches) = system.sample("Context Switches/sec") {
            let sample = Processes {
                context_switches: switches.value,
                ..Processes::default()
            };
            self.context_switches.update(cx, &sample);
        }
        if let Some(all) = system.sample("Processes") {
            // Windows does not say how many of them run
            let sample = Processes {
                running: all.value,
                ..Processes::default()
            };
            self.processes.update(cx, &sample);
        }
        self.threads.update(cx, system);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::{Algorithm, perf::FakeObject};

    use super::*;
    use crate::modules::windows::Rig;

    #[test]
    fn charts_are_those_of_c() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let system = FakeObject::new("System").counters(SYSTEM.counters);
        rig.setup
            .shared
            .machine
            .set([system.row(&[120, 5_000_000, 1900, 3])]);
        rig.collect().unwrap();

        for (id, context, family, units, priority, dimension, algorithm, value) in [
            (
                "system.ctxt",
                "system.ctxt",
                "processes",
                "context switches/s",
                800,
                "switches",
                Algorithm::Incremental,
                5_000_000,
            ),
            (
                "system.processes",
                "system.processes",
                "processes",
                "processes",
                600,
                "running",
                Algorithm::Absolute,
                120,
            ),
            (
                "system.threads",
                "system.threads",
                "processes",
                "threads",
                8001,
                "threads",
                Algorithm::Absolute,
                1900,
            ),
            (
                "system.processor_queue",
                "system.processor_queue_length",
                "system",
                "threads",
                801,
                "threads",
                Algorithm::Absolute,
                3,
            ),
        ] {
            let chart = rig.recorder.chart(id).expect(id);
            let about = (
                &*chart.context,
                &*chart.family,
                &*chart.units,
                chart.priority,
            );
            assert_eq!(about, (context, family, units, priority));
            let [only] = &chart.dimensions[..] else {
                panic!("{id}: {:?}", chart.dimensions);
            };
            assert_eq!(
                (&*only.id, only.algorithm, only.value),
                (dimension, algorithm, Some(value))
            );
        }
        assert_eq!(rig.recorder.live().len(), 4);
    }
}
