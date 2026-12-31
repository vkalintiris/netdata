// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/vmstat`.

mod charts;

use super::proc_module;
use crate::{
    Charts, Cx, Env, Failure, Instance, KeptFile, Key, Keys, Module, ModuleDef, Separators, Start,
    Toggle,
    common::{PAGE_FAULTS, PageFaults},
    read_once, sys,
};

use charts::CHARTS;

use super::numa;

pub(super) const MODULE: ModuleDef = proc_module("/proc/vmstat", "vmstat", Start::Module(start));

/// The counters of the file that have a chart.
#[derive(Clone, Copy, Debug, Default)]
struct VmStat {
    /// Old kernels do not count what is an `Option`.
    oom_kill: Option<u64>,
    pgfault: u64,
    pgmajfault: u64,
    pgpgin: u64,
    pgpgout: u64,
    pswpin: u64,
    pswpout: u64,
    numa_foreign: u64,
    numa_hint_faults: u64,
    numa_hint_faults_local: u64,
    numa_huge_pte_updates: u64,
    numa_interleave: u64,
    numa_local: u64,
    numa_other: u64,
    numa_pages_migrated: u64,
    numa_pte_updates: u64,
    compact_stall: u64,
    compact_fail: u64,
    compact_success: u64,
    thp_fault_alloc: Option<u64>,
    thp_fault_fallback: Option<u64>,
    thp_fault_fallback_charge: Option<u64>,
    thp_collapse_alloc: Option<u64>,
    thp_collapse_alloc_failed: Option<u64>,
    thp_file_alloc: Option<u64>,
    thp_file_fallback: Option<u64>,
    thp_file_fallback_charge: Option<u64>,
    thp_file_mapped: Option<u64>,
    thp_split_page: Option<u64>,
    thp_split_page_failed: Option<u64>,
    thp_deferred_split_page: Option<u64>,
    thp_split_pmd: Option<u64>,
    thp_zero_page_alloc: Option<u64>,
    thp_zero_page_alloc_failed: Option<u64>,
    thp_swpout: Option<u64>,
    thp_swpout_fallback: Option<u64>,
    balloon_inflate: u64,
    balloon_deflate: u64,
    balloon_migrate: u64,
    ksm_swpin_copy: Option<u64>,
    cow_ksm: Option<u64>,
    /// Counted since Linux 5.19; zswap is older.
    zswpin: Option<u64>,
    zswpout: Option<u64>,
    /// Not from the file: what is there, and the size of a page in bytes.
    swap: bool,
    zswap: bool,
    ksm: bool,
    /// There are several NUMA nodes and they counted something.
    numa_active: bool,
    page_size: i32,
}

macro_rules! keys {
    ($($name:literal => $field:ident $($some:ident)?),* $(,)?) => {
        &[$(($name, |m: &mut VmStat, v| m.$field = keys!(@value v $($some)?))),*]
    };
    (@value $v:ident) => { $v };
    (@value $v:ident some) => { Some($v) };
}

static KEYS: &[Key<VmStat>] = keys!(
    "oom_kill" => oom_kill some,
    "zswpin" => zswpin some,
    "zswpout" => zswpout some,
    "pgfault" => pgfault,
    "pgmajfault" => pgmajfault,
    "pgpgin" => pgpgin,
    "pgpgout" => pgpgout,
    "pswpin" => pswpin,
    "pswpout" => pswpout,
    "numa_foreign" => numa_foreign,
    "numa_hint_faults" => numa_hint_faults,
    "numa_hint_faults_local" => numa_hint_faults_local,
    "numa_huge_pte_updates" => numa_huge_pte_updates,
    "numa_interleave" => numa_interleave,
    "numa_local" => numa_local,
    "numa_other" => numa_other,
    "numa_pages_migrated" => numa_pages_migrated,
    "numa_pte_updates" => numa_pte_updates,
    "compact_stall" => compact_stall,
    "compact_fail" => compact_fail,
    "compact_success" => compact_success,
    "thp_fault_alloc" => thp_fault_alloc some,
    "thp_fault_fallback" => thp_fault_fallback some,
    "thp_fault_fallback_charge" => thp_fault_fallback_charge some,
    "thp_collapse_alloc" => thp_collapse_alloc some,
    "thp_collapse_alloc_failed" => thp_collapse_alloc_failed some,
    "thp_file_alloc" => thp_file_alloc some,
    "thp_file_fallback" => thp_file_fallback some,
    "thp_file_fallback_charge" => thp_file_fallback_charge some,
    "thp_file_mapped" => thp_file_mapped some,
    // The name before Linux 4.5 for the same event, a huge page split into base pages. Those kernels had no split of
    // the mapping alone, so they split the page more often.
    "thp_split" => thp_split_page some,
    "thp_split_page" => thp_split_page some,
    "thp_split_page_failed" => thp_split_page_failed some,
    "thp_deferred_split_page" => thp_deferred_split_page some,
    "thp_split_pmd" => thp_split_pmd some,
    "thp_zero_page_alloc" => thp_zero_page_alloc some,
    "thp_zero_page_alloc_failed" => thp_zero_page_alloc_failed some,
    "thp_swpout" => thp_swpout some,
    "thp_swpout_fallback" => thp_swpout_fallback some,
    "balloon_inflate" => balloon_inflate,
    "balloon_deflate" => balloon_deflate,
    "balloon_migrate" => balloon_migrate,
    "ksm_swpin_copy" => ksm_swpin_copy some,
    "cow_ksm" => cow_ksm some,
);

impl VmStat {
    fn has_numa_events(&self) -> bool {
        [
            self.numa_local,
            self.numa_foreign,
            self.numa_interleave,
            self.numa_other,
            self.numa_pte_updates,
            self.numa_huge_pte_updates,
            self.numa_hint_faults,
            self.numa_hint_faults_local,
            self.numa_pages_migrated,
        ]
        .iter()
        .any(|count| *count != 0)
    }
}

struct Collector {
    file: KeptFile,
    keys: Keys<VmStat>,
    /// What the host has, asked once.
    host: VmStat,
    /// Whether to show NUMA when the user says nothing; known after the first sample.
    numa_active: Option<bool>,
    several_nodes: bool,
    faults: Charts<PageFaults>,
    charts: Charts<VmStat>,
}

/// Whether there is swap, when the daemon starts.
fn has_swap(env: &Env) -> bool {
    let meminfo = read_once(&env.host_path("/proc/meminfo")).unwrap_or_default();
    let swap = |line| match Separators::new(":").first(line) {
        Some(["SwapTotal", total]) => Some(crate::number(total)),
        _ => None,
    };
    meminfo.lines().find_map(swap).unwrap_or(0) > 0
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let file = KeptFile::open(env.path("filename to monitor", "/proc/vmstat"))?;
    let faults = env.table(&PAGE_FAULTS).charts(Instance::default());
    let numa_toggle = env
        .options()
        .toggle("system-wide numa metric summary", Toggle::Auto);
    let charts = env.table(&CHARTS).charts(Instance::default());
    let is = |path: &str, value: &str| {
        read_once(&env.host_path(path)).is_ok_and(|text| text.trim() == value)
    };
    let host = VmStat {
        swap: has_swap(env),
        zswap: is("/sys/module/zswap/parameters/enabled", "Y"),
        ksm: is("/sys/kernel/mm/ksm/run", "1"),
        page_size: i32::try_from(sys::page_size()).unwrap_or(4096),
        ..VmStat::default()
    };
    Ok(Box::new(Collector {
        file,
        keys: Keys::new(KEYS),
        host,
        numa_active: None,
        // nothing to compare with one node
        several_nodes: numa_toggle == Toggle::Auto && numa::nodes(env).names.len() >= 2,
        faults,
        charts,
    }))
}

impl Module for Collector {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mut vmstat = self.host;
        let text = self.file.read()?;
        self.keys
            .read_lines(&mut vmstat, text, &Separators::new(":"));
        let several = self.several_nodes;
        vmstat.numa_active = *self
            .numa_active
            .get_or_insert_with(|| several && vmstat.has_numa_events());

        let faults = PageFaults {
            minor: vmstat.pgfault,
            major: vmstat.pgmajfault,
        };
        self.faults.update(cx, &faults);
        self.charts.update(cx, &vmstat);
        Ok(())
    }
}
