// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/softnet_stat`: a line of hexadecimal counters for each CPU.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Devices, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators,
    Start, Table, Value, dim, hex,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/net/softnet_stat", "softnet", Start::Module(start));

const MAX_CPUS: usize = 200;
/// The places of the columns that are shown: processed, dropped, squeezed, received_rps, flow_limit_count.
const COLUMNS: [usize; 5] = [0, 1, 2, 9, 10];
const WORDS: Separators = Separators::SPACE;

/// The counters of one CPU, or the sum of them. Older kernels have fewer columns.
#[derive(Clone, Copy, Default)]
struct Softnet([Option<u32>; 5]);

impl Softnet {
    fn parse(line: &str) -> Self {
        let mut columns = WORDS.words(line);
        let mut at = 0;
        Self(COLUMNS.map(|column| {
            let word = columns.nth(column - at);
            at = column + 1;
            // the counters of the kernel have 32 bits
            word.map(|word| hex(word) as u32)
        }))
    }
    /// The sum wraps as the counters do, so that the rate of it stays right.
    fn add(&mut self, cpu: Self) {
        for (sum, value) in self.0.iter_mut().zip(cpu.0) {
            if let Some(value) = value {
                *sum = Some(sum.unwrap_or(0).wrapping_add(value));
            }
        }
    }
}

const DIMS: &[crate::Dim<Softnet>] = &[
    dim("processed").incremental(|s| Value::or_absent(s.0[0])),
    dim("dropped").incremental(|s| Value::or_absent(s.0[1])),
    dim("squeezed").incremental(|s| Value::or_absent(s.0[2])),
    dim("received_rps").incremental(|s| Value::or_absent(s.0[3])),
    dim("flow_limit_count").incremental(|s| Value::or_absent(s.0[4])),
];

static SYSTEM: [ChartDef<Softnet>; 1] = [ChartDef {
    type_id: "system",
    id: "softnet_stat",
    family: "softnet_stat",
    title: "System softnet_stat",
    units: "events/s",
    priority: 955,
    dims: DIMS,
    ..ChartDef::LINE
}];

/// The instance is the CPU, and its number is added to the priority.
static PER_CORE: [ChartDef<Softnet>; 1] = [ChartDef {
    type_id: "cpu",
    id: "{}_softnet_stat",
    context: "cpu.softnet_stat",
    family: "softnet_stat",
    title: "CPU softnet_stat",
    units: "events/s",
    priority: 4101,
    dims: DIMS,
    ..ChartDef::LINE
}];

struct SoftnetStat {
    file: KeptFile,
    system: Charts<Softnet>,
    /// None unless the option asks for them.
    per_core: Option<Table<Softnet>>,
    cpus: Devices<usize, Charts<Softnet>>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let per_core = env.options().boolean("softnet_stat per core", false);
    Ok(Box::new(SoftnetStat {
        system: env.table(&SYSTEM).charts(Instance::default()),
        per_core: per_core.then(|| env.table(&PER_CORE)),
        file: KeptFile::open(env.path("filename to monitor", "/proc/net/softnet_stat"))?,
        cpus: Devices::default(),
    }))
}

impl Module for SoftnetStat {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            file,
            system,
            per_core,
            cpus,
        } = self;
        cpus.scan(|cpus| {
            let text = file.read()?;
            if text.trim().is_empty() {
                return Err(Failure::disable("softnet_stat is empty"));
            }
            let mut total = Softnet::default();
            for (cpu, line) in text.lines().take(MAX_CPUS).enumerate() {
                let sample = Softnet::parse(line);
                total.add(sample);
                if let Some(table) = per_core {
                    let new = || {
                        let instance = Instance::new(format!("cpu{cpu}"));
                        table.charts(instance.priority(i32::try_from(cpu).unwrap_or(0)))
                    };
                    cpus.visit(&cpu, new).update(cx, &sample);
                }
            }
            system.update(cx, &total);
            Ok(())
        })
    }
}
