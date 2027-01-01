// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory of the machine, and what Windows can promise to programs.

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{
    Charts, Cx, Failure, Instance, Module,
    common::{MEMORY, Memory, SWAP, Swap},
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    module: "GetSystemRam",
    ..windows_module::<Ram>("GetSystemRAM")
};

struct Ram {
    memory: Charts<Memory>,
    swap: Charts<Swap>,
}

impl Collector for Ram {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        // `mem.available` is made by the module of the counters of `Memory`
        let (ram, _) = MEMORY.split_at(1);
        Ok(Box::new(Self {
            memory: env.table(ram).charts(Instance::default()),
            swap: env.table(&SWAP).charts(Instance::default()),
        }))
    }
}

impl Module for Ram {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let unknown = || Failure::Skip("Windows does not tell the state of its memory".into());
        let ram = nd_sys::memory().ok_or_else(unknown)?;
        let memory = Memory {
            free: ram.available,
            used: ram.total.saturating_sub(ram.available),
            ..Memory::default()
        };
        self.memory.update(cx, &memory);

        // Not the page files: all that programs may allocate, so memory and page files together. Alerts and dashboards
        // know this chart with that meaning.
        let commit = nd_sys::windows::commit().ok_or_else(unknown)?;
        let swap = Swap {
            free: commit.available,
            used: commit.total.saturating_sub(commit.available),
        };
        self.swap.update(cx, &swap);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::modules::windows::Rig;

    #[test]
    fn charts_add_up_to_what_the_machine_has() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        rig.collect().unwrap();
        assert_eq!(rig.recorder.live(), ["mem.swap", "system.ram"]);
        for (chart, total) in [
            ("system.ram", nd_sys::physical_memory()),
            ("mem.swap", nd_sys::windows::commit().unwrap().total),
        ] {
            let chart = rig.recorder.chart(chart).unwrap();
            assert_eq!(chart.module, "GetSystemRam");
            let values = chart.dimensions.iter().map(|d| (&*d.id, d.value.unwrap()));
            let (ids, values): (Vec<_>, Vec<_>) = values.unzip();
            assert_eq!(ids, ["free", "used"]);
            assert_eq!(values.iter().sum::<i64>().cast_unsigned(), total);
        }
    }
}
