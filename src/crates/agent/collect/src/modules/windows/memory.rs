// SPDX-License-Identifier: GPL-3.0-or-later
//! What the memory manager of Windows counts. How much memory there is, is in `ram.rs`.

use nd_collect_framework::perf::{CounterType, Object, Row};

use super::{Collector, Env, ModuleDef, OneRow, windows_module};
use crate::{
    ChartDef, Charts, Cx, Failure, Instance, Module,
    common::{MEMORY, Memory, PAGE_FAULTS, PageFaults},
    dim,
};

pub(super) const MODULE: ModuleDef = windows_module::<Manager>("PerflibMemory");

/// Bytes in a page, on every processor that Windows runs on now.
pub(super) const PAGE_SIZE: i32 = 4096;

static OBJECT: Object = Object {
    name: "Memory",
    counters: &[
        "Page Faults/sec",
        "Pages/sec",
        "Available Bytes",
        "Page Reads/sec",
        "Page Writes/sec",
        "Pages Input/sec",
        "Pages Output/sec",
        "Committed Bytes",
        "Commit Limit",
        "Cache Bytes",
        "Cache Bytes Peak",
        "System Cache Resident Bytes",
        "Free & Zero Page List Bytes",
        "Modified Page List Bytes",
        "Standby Cache Core Bytes",
        "Standby Cache Normal Priority Bytes",
        "Standby Cache Reserve Bytes",
        "Pool Paged Bytes",
        "Pool Nonpaged Bytes",
        "Pool Paged Resident Bytes",
        "Pool Paged Allocs",
        "Pool Nonpaged Allocs",
        "Free System Page Table Entries",
        "System Code Resident Bytes",
        "System Code Total Bytes",
        "System Driver Resident Bytes",
        "System Driver Total Bytes",
        "Cache Faults/sec",
        "Demand Zero Faults/sec",
        "Transition Faults/sec",
        "Write Copies/sec",
        "Transition Pages RePurposed/sec",
    ],
};

static CHARTS: [ChartDef<Row>; 13] = [
    ChartDef {
        type_id: "mem",
        id: "swap_operations",
        context: "mem.swap_iops",
        family: "swap",
        title: "Swap Operations",
        units: "operations/s",
        priority: 1037,
        dims: &[
            dim("read").incremental(|m: &Row| m.raw("Page Reads/sec")),
            dim("write")
                .scale(1, -1)
                .incremental(|m: &Row| m.raw("Page Writes/sec")),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "mem",
        id: "swapio",
        family: "swap",
        title: "Swap I/O",
        units: "KiB/s",
        priority: 1038,
        dims: &[
            dim("in")
                .scale(PAGE_SIZE, 1024)
                .incremental(|m: &Row| m.raw("Pages Input/sec")),
            dim("out")
                .scale(-PAGE_SIZE, 1024)
                .incremental(|m: &Row| m.raw("Pages Output/sec")),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "mem",
        id: "committed",
        family: "mem",
        title: "Committed Memory",
        units: "bytes",
        priority: 1030,
        dims: &[
            dim("committed").absolute(|m: &Row| m.raw("Committed Bytes")),
            dim("limit").absolute(|m: &Row| m.raw("Commit Limit")),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "mem",
        id: "system_cache",
        family: "mem",
        title: "System Cache Memory",
        units: "bytes",
        priority: 1042,
        dims: &[
            dim("cache").absolute(|m: &Row| m.raw("Cache Bytes")),
            dim("peak").absolute(|m: &Row| m.raw("Cache Bytes Peak")),
            dim("resident").absolute(|m: &Row| m.raw("System Cache Resident Bytes")),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "mem",
        id: "page_lists",
        family: "mem",
        title: "Memory Page Lists",
        units: "bytes",
        priority: 1041,
        dims: &[
            dim("free").absolute(|m: &Row| m.raw("Free & Zero Page List Bytes")),
            dim("modified").absolute(|m: &Row| m.raw("Modified Page List Bytes")),
            dim("standby_core").absolute(|m: &Row| m.raw("Standby Cache Core Bytes")),
            dim("standby_normal").absolute(|m: &Row| m.raw("Standby Cache Normal Priority Bytes")),
            dim("standby_reserve").absolute(|m: &Row| m.raw("Standby Cache Reserve Bytes")),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "mem",
        id: "system_pool",
        context: "mem.system_pool_size",
        family: "mem",
        title: "System Memory Pool",
        units: "bytes",
        priority: 1039,
        dims: &[
            dim("paged").absolute(|m: &Row| m.raw("Pool Paged Bytes")),
            dim("non-paged").absolute(|m: &Row| m.raw("Pool Nonpaged Bytes")),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "mem",
        id: "system_pool_paged",
        family: "mem",
        title: "Paged System Memory Pool",
        units: "bytes",
        priority: 1044,
        dims: &[dim("resident").absolute(|m: &Row| m.raw("Pool Paged Resident Bytes"))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "mem",
        id: "system_pool_allocs",
        family: "mem",
        title: "System Pool Allocations",
        units: "allocations/s",
        priority: 1043,
        dims: &[
            dim("paged").incremental(|m: &Row| m.raw("Pool Paged Allocs")),
            dim("non-paged").incremental(|m: &Row| m.raw("Pool Nonpaged Allocs")),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "mem",
        id: "free_system_page_table_entries",
        context: "mem.system_page_table_entries",
        family: "mem",
        title: "Unused page table entries.",
        units: "pages",
        priority: 1040,
        dims: &[dim("free").absolute(|m: &Row| m.raw("Free System Page Table Entries"))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "mem",
        id: "system_code",
        family: "mem",
        title: "System Code Memory",
        units: "bytes",
        priority: 1045,
        dims: &[
            dim("resident").absolute(|m: &Row| m.raw("System Code Resident Bytes")),
            dim("total").absolute(|m: &Row| m.raw("System Code Total Bytes")),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "mem",
        id: "system_drivers",
        family: "mem",
        title: "System Driver Memory",
        units: "bytes",
        priority: 1046,
        dims: &[
            dim("resident").absolute(|m: &Row| m.raw("System Driver Resident Bytes")),
            dim("total").absolute(|m: &Row| m.raw("System Driver Total Bytes")),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "mem",
        id: "page_faults_breakdown",
        family: "page faults",
        title: "Memory Page Fault Breakdown",
        units: "faults/s",
        priority: 1051,
        dims: &[
            dim("cache").incremental(|m: &Row| m.raw("Cache Faults/sec")),
            dim("demand_zero").incremental(|m: &Row| m.raw("Demand Zero Faults/sec")),
            dim("transition").incremental(|m: &Row| m.raw("Transition Faults/sec")),
            dim("write_copies").incremental(|m: &Row| m.raw("Write Copies/sec")),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "mem",
        id: "transition_repurposed",
        family: "page faults",
        title: "Transition Pages Repurposed",
        units: "pages/s",
        priority: 1052,
        dims: &[dim("repurposed").incremental(|m: &Row| m.raw("Transition Pages RePurposed/sec"))],
        ..ChartDef::LINE
    },
];

/// The faults that needed no disk, and the pages that were read from it or written to it.
fn page_faults(memory: &Row) -> Option<PageFaults> {
    let all = memory.sample("Page Faults/sec")?;
    let major = memory.sample("Pages/sec")?.value;
    // Both have 32 bits and wrap. Their difference wraps with them, so a wrap is no fall to zero and no spike after it.
    let minor = if all.kind == CounterType::COUNTER {
        u64::from((all.value as u32).wrapping_sub(major as u32))
    } else {
        all.value.saturating_sub(major)
    };
    Some(PageFaults { minor, major })
}

struct Manager {
    memory: OneRow,
    faults: Charts<PageFaults>,
    available: Charts<Memory>,
    charts: Charts<Row>,
}

impl Collector for Manager {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        // `system.ram` is made by the module of the RAM
        let (_, available) = MEMORY.split_at(1);
        Ok(Box::new(Self {
            memory: OneRow::new(env, &OBJECT),
            faults: env.table(&PAGE_FAULTS).charts(Instance::default()),
            available: env.table(available).charts(Instance::default()),
            charts: env.table(&CHARTS).charts(Instance::default()),
        }))
    }
}

impl Module for Manager {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        // without the object the charts stay and get a gap
        let Some(memory) = self.memory.read(cx)? else {
            return Ok(());
        };
        if memory.is_new() {
            self.faults.restart_rates();
            self.charts.restart_rates();
        }
        if let Some(faults) = page_faults(memory) {
            self.faults.update(cx, &faults);
        }
        let available = Memory {
            available: memory.sample("Available Bytes").map(|s| s.value),
            ..Memory::default()
        };
        self.available.update(cx, &available);
        self.charts.update(cx, memory);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::{Algorithm, perf::FakeObject};

    use super::*;
    use crate::modules::windows::Rig;

    /// Each counter has its place in the list as its value, the first two those given.
    fn object(faults: u64, pages: u64) -> FakeObject {
        let mut values: Vec<u64> = (0..).take(OBJECT.counters.len()).collect();
        values.splice(..2, [faults, pages]);
        let object = FakeObject::new("Memory").counter(OBJECT.counters[0], CounterType::COUNTER);
        object.counters(&OBJECT.counters[1..]).row(&values)
    }

    #[test]
    fn charts_are_those_of_c() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        rig.setup.shared.machine.set([object(1000, 10)]);
        rig.collect().unwrap();

        let of = |id: &str| {
            let chart = rig.recorder.chart(id).expect(id);
            let dims: Vec<_> = chart
                .dimensions
                .iter()
                .map(|d| {
                    format!(
                        "{} {} {}/{}",
                        d.id,
                        d.value.unwrap(),
                        d.multiplier,
                        d.divisor
                    )
                })
                .collect();
            format!("{} {} {}", chart.context, chart.priority, dims.join(", "))
        };
        for (id, expected) in [
            (
                "mem.pgfaults",
                "mem.pgfaults 1050 minor 990 1/1, major 10 -1/1",
            ),
            ("mem.available", "mem.available 1010 avail 2 1/1048576"),
            (
                "mem.swap_operations",
                "mem.swap_iops 1037 read 3 1/1, write 4 1/-1",
            ),
            (
                "mem.swapio",
                "mem.swapio 1038 in 5 4096/1024, out 6 -4096/1024",
            ),
            (
                "mem.committed",
                "mem.committed 1030 committed 7 1/1, limit 8 1/1",
            ),
            (
                "mem.system_pool",
                "mem.system_pool_size 1039 paged 17 1/1, non-paged 18 1/1",
            ),
            (
                "mem.free_system_page_table_entries",
                "mem.system_page_table_entries 1040 free 22 1/1",
            ),
            (
                "mem.transition_repurposed",
                "mem.transition_repurposed 1052 repurposed 31 1/1",
            ),
        ] {
            assert_eq!(of(id), expected, "{id}");
        }
        assert_eq!(rig.recorder.live().len(), 2 + CHARTS.len());
        let lists = rig.recorder.chart("mem.page_lists").unwrap();
        assert!(
            lists
                .dimensions
                .iter()
                .all(|d| d.algorithm == Algorithm::Absolute)
        );
        let faults = rig.recorder.chart("mem.page_faults_breakdown").unwrap();
        assert!(
            faults
                .dimensions
                .iter()
                .all(|d| d.algorithm == Algorithm::Incremental)
        );
    }

    #[test]
    fn minor_faults_go_on_when_the_counter_of_all_wraps() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let machine = rig.setup.shared.machine.clone();
        let minor = |rig: &Rig| {
            let faults = rig.recorder.chart("mem.pgfaults").unwrap();
            faults.value("minor").unwrap() as u32
        };
        machine.set([object(u64::from(u32::MAX) - 9, 100)]);
        rig.collect().unwrap();
        let before = minor(&rig);
        // 30 faults, 5 of them of pages, and the counter is past its end
        machine.set([object(20, 105)]);
        rig.after(1).unwrap();
        assert_eq!(minor(&rig).wrapping_sub(before), 25);
    }

    #[test]
    fn a_missing_object_makes_no_chart() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        rig.collect().unwrap();
        assert!(rig.recorder.live().is_empty());
    }
}
