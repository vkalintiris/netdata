// SPDX-License-Identifier: GPL-3.0-or-later
//! How many objects of the kernel there are, by which programs wait for each other.

use nd_collect_framework::perf::{Object, Row};

use super::{Collector, Env, ModuleDef, OneRow, windows_module};
use crate::{ChartDef, Charts, Cx, Failure, Instance, Module, common::SEMAPHORES, dim};

pub(super) const MODULE: ModuleDef = windows_module::<Objects>("PerflibObjects");

static OBJECTS: Object = Object {
    name: "Objects",
    counters: &["Semaphores", "Mutexes"],
};

static MUTEXES: [ChartDef<Row>; 1] = [ChartDef {
    type_id: "system",
    id: "ipc_mutexes",
    family: "ipc",
    title: "IPC Mutexes",
    units: "mutexes",
    priority: 1204,
    dims: &[dim("mutexes").absolute(|o: &Row| o.raw("Mutexes"))],
    ..ChartDef::AREA
}];

struct Objects {
    objects: OneRow,
    semaphores: Charts<u64>,
    mutexes: Charts<Row>,
}

impl Collector for Objects {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            objects: OneRow::new(env, &OBJECTS),
            semaphores: env.table(&SEMAPHORES).charts(Instance::default()),
            mutexes: env.table(&MUTEXES).charts(Instance::default()),
        }))
    }
}

impl Module for Objects {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        // without the object the charts stay and get a gap
        let Some(objects) = self.objects.read(cx)? else {
            return Ok(());
        };
        if let Some(semaphores) = objects.sample("Semaphores") {
            self.semaphores.update(cx, &semaphores.value);
        }
        self.mutexes.update(cx, objects);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    #[test]
    fn charts_have_the_numbers_of_the_object() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let objects = |values| {
            FakeObject::new("Objects")
                .counters(OBJECTS.counters)
                .row(values)
        };
        rig.setup.shared.machine.set([objects(&[1500, 700])]);
        rig.collect().unwrap();

        let semaphores = rig.recorder.chart("system.ipc_semaphores").unwrap();
        assert_eq!(semaphores.value("semaphores"), Some(1500));
        assert_eq!(semaphores.plugin, "windows.plugin");
        assert_eq!(semaphores.module, "PerflibObjects");
        let mutexes = rig.recorder.chart("system.ipc_mutexes").unwrap();
        assert_eq!(mutexes.context, "system.ipc_mutexes");
        assert_eq!(mutexes.value("mutexes"), Some(700));
    }

    #[test]
    fn a_missing_counter_or_object_ends_no_chart() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        // this Windows has no such object
        rig.collect().unwrap();
        assert!(rig.recorder.live().is_empty());

        let only_mutexes = || FakeObject::new("Objects").counters(&["Mutexes"]).row(&[7]);
        rig.setup.shared.machine.set([only_mutexes()]);
        // names are read again at most once a minute
        rig.after(60).unwrap();
        assert_eq!(rig.recorder.live(), ["system.ipc_mutexes"]);

        rig.setup.shared.machine.set([]);
        rig.after(1).unwrap();
        let mutexes = rig.recorder.chart("system.ipc_mutexes").unwrap();
        assert_eq!((mutexes.updates, mutexes.obsolete), (1, false));
    }
}
