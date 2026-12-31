// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts, over the events counted in one interval.
//!
//! Charts in a unit per second divide the count by the seconds of the interval. Those of the software counters show the
//! count of the interval.

use std::collections::{BTreeMap, BTreeSet};

use nd_plugin::{ChartDef, Dim, Factor, Value, dim};

use crate::events::Event;

pub struct Counts {
    /// The events that have a counter. A dimension of another one is not made.
    pub open: BTreeSet<Event>,
    pub counted: BTreeMap<Event, u64>,
    /// Seconds between collections.
    pub seconds: i32,
}

impl Counts {
    fn value(&self, event: Event) -> Value {
        if !self.open.contains(&event) {
            return Value::Absent;
        }
        Value::or_gap(self.counted.get(&event).copied())
    }

    /// Instructions for each cycle, in hundredths.
    fn instructions_per_cycle(&self) -> Value {
        let (instructions, cycles) = (Event::Instructions, Event::CpuCycles);
        if !self.open.contains(&instructions) || !self.open.contains(&cycles) {
            return Value::Absent;
        }
        let ratio = self.counted.get(&instructions).and_then(|&instructions| {
            let &cycles = self.counted.get(&cycles)?;
            (u128::from(instructions) * 100).checked_div(cycles.into())
        });
        Value::or_gap(ratio.map(|ratio| u64::try_from(ratio).unwrap_or(u64::MAX)))
    }
}

/// Shows a count of the interval as a rate.
const fn per_second(count: Dim<Counts>) -> Dim<Counts> {
    Dim {
        divisor: Factor::Of(|counts| counts.seconds),
        ..count
    }
}

/// A rate that is drawn below the axis.
const fn written(count: Dim<Counts>) -> Dim<Counts> {
    Dim {
        multiplier: Factor::Fixed(-1),
        ..per_second(count)
    }
}

const HARDWARE: ChartDef<Counts> = ChartDef {
    type_id: "perf",
    family: "hardware",
    ..ChartDef::LINE
};

const SOFTWARE: ChartDef<Counts> = ChartDef {
    family: "software",
    ..HARDWARE
};

const CACHE: ChartDef<Counts> = ChartDef {
    family: "cache",
    units: "events/s",
    ..HARDWARE
};

/// A dimension that shows the rate of one event.
macro_rules! rate {
    ($id:literal, $event:ident) => {
        per_second(dim($id).absolute(|c: &Counts| c.value(Event::$event)))
    };
}

/// The same below the axis.
macro_rules! write_rate {
    ($id:literal, $event:ident) => {
        written(dim($id).absolute(|c: &Counts| c.value(Event::$event)))
    };
}

/// A dimension that shows the count of one event.
macro_rules! count {
    ($id:literal, $event:ident) => {
        dim($id).absolute(|c: &Counts| c.value(Event::$event))
    };
}

pub static CHARTS: [ChartDef<Counts>; 17] = [
    ChartDef {
        id: "cpu_cycles",
        title: "CPU cycles",
        units: "cycles/s",
        priority: 8800,
        dims: &[rate!("cpu", CpuCycles), rate!("ref_cpu", RefCpuCycles)],
        ..HARDWARE
    },
    ChartDef {
        id: "instructions",
        title: "Instructions",
        units: "instructions/s",
        priority: 8801,
        dims: &[rate!("instructions", Instructions)],
        ..HARDWARE
    },
    ChartDef {
        id: "instructions_per_cycle",
        title: "Instructions per Cycle(IPC)",
        units: "instructions/cycle",
        priority: 8802,
        dims: &[dim("ipc")
            .scale(1, 100)
            .absolute(Counts::instructions_per_cycle)],
        ..HARDWARE
    },
    ChartDef {
        id: "branch_instructions",
        title: "Branch instructions",
        units: "instructions/s",
        priority: 8803,
        dims: &[
            rate!("instructions", BranchInstructions),
            rate!("misses", BranchMisses),
        ],
        ..HARDWARE
    },
    ChartDef {
        id: "cache",
        title: "Cache operations",
        units: "operations/s",
        priority: 8804,
        dims: &[
            rate!("references", CacheReferences),
            rate!("misses", CacheMisses),
        ],
        ..HARDWARE
    },
    ChartDef {
        id: "bus_cycles",
        title: "Bus cycles",
        units: "cycles/s",
        priority: 8805,
        dims: &[rate!("bus", BusCycles)],
        ..HARDWARE
    },
    ChartDef {
        id: "stalled_cycles",
        title: "Stalled frontend and backend cycles",
        units: "cycles/s",
        priority: 8806,
        dims: &[
            rate!("frontend", StalledCyclesFrontend),
            rate!("backend", StalledCyclesBackend),
        ],
        ..HARDWARE
    },
    ChartDef {
        id: "migrations",
        title: "CPU migrations",
        units: "migrations",
        priority: 8810,
        dims: &[count!("migrations", CpuMigrations)],
        ..SOFTWARE
    },
    ChartDef {
        id: "alignment_faults",
        title: "Alignment faults",
        units: "faults",
        priority: 8811,
        dims: &[count!("faults", AlignmentFaults)],
        ..SOFTWARE
    },
    ChartDef {
        id: "emulation_faults",
        title: "Emulation faults",
        units: "faults",
        priority: 8812,
        dims: &[count!("faults", EmulationFaults)],
        ..SOFTWARE
    },
    ChartDef {
        id: "l1d_cache",
        title: "L1D cache operations",
        priority: 8820,
        dims: &[
            rate!("read_access", L1dReadAccess),
            rate!("read_misses", L1dReadMiss),
            write_rate!("write_access", L1dWriteAccess),
            write_rate!("write_misses", L1dWriteMiss),
        ],
        ..CACHE
    },
    ChartDef {
        id: "l1d_cache_prefetch",
        title: "L1D prefetch cache operations",
        units: "prefetches/s",
        priority: 8821,
        dims: &[rate!("prefetches", L1dPrefetchAccess)],
        ..CACHE
    },
    ChartDef {
        id: "l1i_cache",
        title: "L1I cache operations",
        priority: 8822,
        dims: &[
            rate!("read_access", L1iReadAccess),
            rate!("read_misses", L1iReadMiss),
        ],
        ..CACHE
    },
    ChartDef {
        id: "ll_cache",
        title: "LL cache operations",
        priority: 8823,
        dims: &[
            rate!("read_access", LlReadAccess),
            rate!("read_misses", LlReadMiss),
            write_rate!("write_access", LlWriteAccess),
            write_rate!("write_misses", LlWriteMiss),
        ],
        ..CACHE
    },
    ChartDef {
        id: "dtlb_cache",
        title: "DTLB cache operations",
        priority: 8824,
        dims: &[
            rate!("read_access", DtlbReadAccess),
            rate!("read_misses", DtlbReadMiss),
            write_rate!("write_access", DtlbWriteAccess),
            write_rate!("write_misses", DtlbWriteMiss),
        ],
        ..CACHE
    },
    ChartDef {
        id: "itlb_cache",
        title: "ITLB cache operations",
        priority: 8825,
        dims: &[
            rate!("read_access", ItlbReadAccess),
            rate!("read_misses", ItlbReadMiss),
        ],
        ..CACHE
    },
    ChartDef {
        id: "pbu_cache",
        title: "PBU cache operations",
        priority: 8826,
        dims: &[rate!("read_access", BpuReadAccess)],
        ..CACHE
    },
];
