// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters this plugin knows: what the kernel calls each one, which of them are scheduled together, and the
//! command line word that selects them.

/// `perf_type_id` of the kernel.
const TYPE_HARDWARE: u32 = 0;
const TYPE_SOFTWARE: u32 = 1;
const TYPE_HW_CACHE: u32 = 3;

/// `perf_hw_cache_id`, `perf_hw_cache_op_id` and `perf_hw_cache_op_result_id` of the kernel.
const L1D: u64 = 0;
const L1I: u64 = 1;
const LL: u64 = 2;
const DTLB: u64 = 3;
const ITLB: u64 = 4;
const BPU: u64 = 5;
const READ: u64 = 0;
const WRITE: u64 = 1;
const PREFETCH: u64 = 2;
const ACCESS: u64 = 0;
const MISS: u64 = 1;

/// Counters of one group are put on the processor's counting unit together, so that their values describe the same
/// stretches of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Cycles,
    InstructionsAndCache,
    Software,
    L1d,
    L1iLlDtlb,
    ItlbBpu,
}

/// What `perf_event_open` needs to know about a counter, and how we treat it.
#[derive(Debug, Clone, Copy)]
pub struct Spec {
    pub type_id: u32,
    pub config: u64,
    pub group: Group,
    pub option: &'static str,
}

fn spec(type_id: u32, config: u64, group: Group, option: &'static str) -> Spec {
    Spec {
        type_id,
        config,
        group,
        option,
    }
}

fn hardware(config: u64, group: Group, option: &'static str) -> Spec {
    spec(TYPE_HARDWARE, config, group, option)
}

fn software(config: u64, option: &'static str) -> Spec {
    spec(TYPE_SOFTWARE, config, Group::Software, option)
}

fn cache(id: u64, operation: u64, result: u64, group: Group, option: &'static str) -> Spec {
    spec(
        TYPE_HW_CACHE,
        id | (operation << 8) | (result << 16),
        group,
        option,
    )
}

/// Makes [`Event`], [`Event::ALL`] and [`Event::spec`] from one line for each event.
macro_rules! events {
    ($($event:ident => $spec:expr,)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Event {
            $($event,)+
        }

        impl Event {
            /// In the order they are opened, which decides the leader of each group.
            pub const ALL: [Event; [$(Event::$event),+].len()] = [$(Event::$event),+];

            pub fn spec(self) -> Spec {
                match self {
                    $(Event::$event => $spec,)+
                }
            }
        }
    };
}

events! {
    CpuCycles => hardware(0, Group::Cycles, "cycles"),
    Instructions => hardware(1, Group::InstructionsAndCache, "instructions"),
    CacheReferences => hardware(2, Group::InstructionsAndCache, "cache"),
    CacheMisses => hardware(3, Group::InstructionsAndCache, "cache"),
    BranchInstructions => hardware(4, Group::InstructionsAndCache, "branch"),
    BranchMisses => hardware(5, Group::InstructionsAndCache, "branch"),
    BusCycles => hardware(6, Group::Cycles, "bus"),
    StalledCyclesFrontend => hardware(7, Group::Cycles, "stalled"),
    StalledCyclesBackend => hardware(8, Group::Cycles, "stalled"),
    RefCpuCycles => hardware(9, Group::Cycles, "cycles"),
    CpuMigrations => software(4, "migrations"),
    AlignmentFaults => software(7, "alignment"),
    EmulationFaults => software(8, "emulation"),
    L1dReadAccess => cache(L1D, READ, ACCESS, Group::L1d, "L1D"),
    L1dReadMiss => cache(L1D, READ, MISS, Group::L1d, "L1D"),
    L1dWriteAccess => cache(L1D, WRITE, ACCESS, Group::L1d, "L1D"),
    L1dWriteMiss => cache(L1D, WRITE, MISS, Group::L1d, "L1D"),
    L1dPrefetchAccess => cache(L1D, PREFETCH, ACCESS, Group::L1d, "L1D-prefetch"),
    L1iReadAccess => cache(L1I, READ, ACCESS, Group::L1iLlDtlb, "L1I"),
    L1iReadMiss => cache(L1I, READ, MISS, Group::L1iLlDtlb, "L1I"),
    LlReadAccess => cache(LL, READ, ACCESS, Group::L1iLlDtlb, "LL"),
    LlReadMiss => cache(LL, READ, MISS, Group::L1iLlDtlb, "LL"),
    LlWriteAccess => cache(LL, WRITE, ACCESS, Group::L1iLlDtlb, "LL"),
    LlWriteMiss => cache(LL, WRITE, MISS, Group::L1iLlDtlb, "LL"),
    DtlbReadAccess => cache(DTLB, READ, ACCESS, Group::L1iLlDtlb, "DTLB"),
    DtlbReadMiss => cache(DTLB, READ, MISS, Group::L1iLlDtlb, "DTLB"),
    DtlbWriteAccess => cache(DTLB, WRITE, ACCESS, Group::L1iLlDtlb, "DTLB"),
    DtlbWriteMiss => cache(DTLB, WRITE, MISS, Group::ItlbBpu, "DTLB"),
    ItlbReadAccess => cache(ITLB, READ, ACCESS, Group::ItlbBpu, "ITLB"),
    ItlbReadMiss => cache(ITLB, READ, MISS, Group::ItlbBpu, "ITLB"),
    BpuReadAccess => cache(BPU, READ, ACCESS, Group::ItlbBpu, "PBU"),
}
