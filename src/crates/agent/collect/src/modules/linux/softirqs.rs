// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/softirqs`.

use super::proc_module;
use crate::{
    ChartDef, Cx, DimensionSpec, DynChart, DynDim, DynTable, Env, Failure, Instance, KeptFile,
    Module, ModuleDef, Separators, Start, Switch, Toggle, Value, number,
};

use super::interrupts::{MAX_NAME, cpu_count, per_core_instance, truncated};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/softirqs", "softirqs", Start::Module(start));

static SYSTEM: ChartDef<()> = ChartDef {
    type_id: "system",
    id: "softirqs",
    family: "softirqs",
    title: "System softirqs",
    units: "softirqs/s",
    priority: 950,
    ..ChartDef::STACKED
};

static PER_CORE: ChartDef<()> = ChartDef {
    type_id: "cpu",
    id: "{}",
    context: "cpu.softirqs",
    family: "softirqs",
    title: "CPU softirqs",
    units: "softirqs/s",
    priority: 3000,
    switch: Switch::OnDemand("interrupts per core", Toggle::No),
    ..ChartDef::STACKED
};

struct Softirqs {
    file: KeptFile,
    /// From the header, once.
    cpus: usize,
    system: DynChart,
    per_core: DynTable,
    cores: Vec<DynChart>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let per_core = env.dynamic(&PER_CORE);
    let path = env.path("filename to monitor", "/proc/softirqs");
    Ok(Box::new(Softirqs {
        file: KeptFile::open(path)?,
        cpus: 0,
        system: env.dynamic(&SYSTEM).chart(Instance::default()),
        per_core,
        cores: Vec::new(),
    }))
}

/// The name of each line and its counters, one for each CPU.
fn rows<'a>(
    text: &'a str,
    separators: &'a Separators,
) -> impl Iterator<Item = (&'a str, impl Iterator<Item = u64> + 'a)> {
    text.lines().skip(1).filter_map(|line| {
        let mut words = separators.words(line);
        Some((words.next()?, words.map(number)))
    })
}

fn dimension(id: &str, value: u64) -> DynDim<'_> {
    DynDim {
        spec: DimensionSpec {
            id,
            name: truncated(id, MAX_NAME),
            algorithm: nd_base::Algorithm::Incremental,
            multiplier: 1,
            divisor: 1,
            hidden: false,
        },
        value: Value::from(value),
    }
}

impl Module for Softirqs {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let text = self.file.read()?;
        if self.cpus == 0 {
            self.cpus = cpu_count(text)?;
        }
        let cpus = self.cpus;
        let separators = Separators::new(":");

        let totals = rows(text, &separators).filter_map(|(id, values)| {
            let total = values.take(cpus).fold(0, u64::wrapping_add);
            (total != 0).then(|| dimension(id, total))
        });
        self.system.update(cx, totals);

        let toggle = self.per_core.toggle();
        if toggle == Toggle::No {
            return Ok(());
        }
        while self.cores.len() < cpus {
            let instance = per_core_instance(self.cores.len(), "softirqs");
            self.cores.push(self.per_core.chart(instance));
        }
        for (cpu, chart) in self.cores.iter_mut().enumerate() {
            // a core that never had any, as one that is offline, gets no chart
            let busy = rows(text, &separators)
                .any(|(_, mut values)| values.nth(cpu).is_some_and(|v| v != 0));
            if !busy {
                continue;
            }
            let dims = rows(text, &separators).filter_map(|(id, mut values)| {
                let value = values.nth(cpu).unwrap_or(0);
                (toggle == Toggle::Yes || value != 0).then(|| dimension(id, value))
            });
            chart.update(cx, dims);
        }
        Ok(())
    }
}
