// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/meminfo`.

mod charts;

use std::sync::Arc;

use super::proc_module;
use crate::{
    Charts, Cx, Env, Failure, Instance, KeptFile, Key, Keys, Module, ModuleDef, Separators, Setup,
    Start,
    common::{MEMORY, Memory, SWAP, Swap},
    read_once,
};

use charts::{CHARTS, SWAPPING};

pub(super) const MODULE: ModuleDef = proc_module("/proc/meminfo", "meminfo", Start::Module(start));

/// The file, in KiB except the numbers of huge pages. None where it matters that the kernel does not say.
#[derive(Clone, Copy, Debug, Default)]
struct Meminfo {
    total: u64,
    free: u64,
    available: Option<u64>,
    buffers: u64,
    cached: u64,
    swap_cached: u64,
    active: u64,
    inactive: u64,
    active_anon: u64,
    inactive_anon: u64,
    active_file: u64,
    inactive_file: u64,
    unevictable: u64,
    mlocked: u64,
    high_total: Option<u64>,
    high_free: u64,
    low_total: u64,
    low_free: u64,
    swap_total: u64,
    swap_free: u64,
    zswap: Option<u64>,
    zswapped: u64,
    dirty: u64,
    writeback: u64,
    shmem: u64,
    reclaimable: Option<u64>,
    slab: u64,
    slab_reclaimable: u64,
    slab_unreclaimable: u64,
    kernel_stack: u64,
    page_tables: u64,
    nfs_unstable: u64,
    bounce: u64,
    fuse_writeback: u64,
    committed: u64,
    vmalloc_used: u64,
    percpu: Option<u64>,
    corrupted: Option<u64>,
    anon_huge: u64,
    shmem_huge: Option<u64>,
    shmem_pmd: Option<u64>,
    file_huge: Option<u64>,
    file_pmd: Option<u64>,
    cma_total: u64,
    cma_free: u64,
    huge_total: Option<u64>,
    huge_free: u64,
    huge_reserved: u64,
    huge_surplus: u64,
    huge_size: u64,
    direct_4k: Option<u64>,
    direct_2m: Option<u64>,
    direct_4m: Option<u64>,
    direct_1g: Option<u64>,
    /// Not from the file: zswap is enabled.
    zswap_enabled: bool,
}

macro_rules! keys {
    ($($name:literal => $field:ident $($some:ident)?),* $(,)?) => {
        &[$(($name, |m: &mut Meminfo, v| m.$field = keys!(@value v $($some)?))),*]
    };
    (@value $v:ident) => { $v };
    (@value $v:ident some) => { Some($v) };
}

static KEYS: &[Key<Meminfo>] = keys!(
    "MemTotal" => total,
    "MemFree" => free,
    "MemAvailable" => available some,
    "Buffers" => buffers,
    "Cached" => cached,
    "SwapCached" => swap_cached,
    "Active" => active,
    "Inactive" => inactive,
    "Active(anon)" => active_anon,
    "Inactive(anon)" => inactive_anon,
    "Active(file)" => active_file,
    "Inactive(file)" => inactive_file,
    "Unevictable" => unevictable,
    "Mlocked" => mlocked,
    "HighTotal" => high_total some,
    "HighFree" => high_free,
    "LowTotal" => low_total,
    "LowFree" => low_free,
    "SwapTotal" => swap_total,
    "SwapFree" => swap_free,
    "Zswap" => zswap some,
    "Zswapped" => zswapped,
    "Dirty" => dirty,
    "Writeback" => writeback,
    "Shmem" => shmem,
    "KReclaimable" => reclaimable some,
    "Slab" => slab,
    "SReclaimable" => slab_reclaimable,
    "SUnreclaim" => slab_unreclaimable,
    "KernelStack" => kernel_stack,
    "PageTables" => page_tables,
    "NFS_Unstable" => nfs_unstable,
    "Bounce" => bounce,
    "WritebackTmp" => fuse_writeback,
    "Committed_AS" => committed,
    "VmallocUsed" => vmalloc_used,
    "Percpu" => percpu some,
    "HardwareCorrupted" => corrupted some,
    "AnonHugePages" => anon_huge,
    "ShmemHugePages" => shmem_huge some,
    "ShmemPmdMapped" => shmem_pmd some,
    "FileHugePages" => file_huge some,
    "FilePmdMapped" => file_pmd some,
    "CmaTotal" => cma_total,
    "CmaFree" => cma_free,
    "HugePages_Total" => huge_total some,
    "HugePages_Free" => huge_free,
    "HugePages_Rsvd" => huge_reserved,
    "HugePages_Surp" => huge_surplus,
    "Hugepagesize" => huge_size,
    "DirectMap4k" => direct_4k some,
    "DirectMap2M" => direct_2m some,
    "DirectMap4M" => direct_4m some,
    "DirectMap1G" => direct_1g some,
);

impl Meminfo {
    /// What applications did not take and the kernel can give back, and what is used. `arc` is the part of the cache of
    /// ZFS that it gives back, which the kernel counts as used.
    fn memory(&self, in_lxc: bool, arc: u64) -> Memory {
        // lxcfs does not count the slab into the memory of the container
        let reclaimable = match (in_lxc, self.reclaimable) {
            (true, _) => 0,
            (false, known) => known.filter(|&k| k > 0).unwrap_or(self.slab_reclaimable),
        };
        let cached = self
            .cached
            .saturating_add(reclaimable)
            .saturating_sub(self.shmem);
        let used = self
            .total
            .saturating_sub(self.free)
            .saturating_sub(cached)
            .saturating_sub(self.buffers);
        let arc = if in_lxc { 0 } else { (arc / 1024).min(used) };
        let bytes = |kib: u64| kib.wrapping_mul(1024);
        Memory {
            free: bytes(self.free),
            used: bytes(used - arc),
            cached: Some(bytes(cached.wrapping_add(arc))),
            buffers: Some(bytes(self.buffers)),
            available: self
                .available
                .map(|available| bytes(available.wrapping_add(arc))),
        }
    }
}

struct Collector {
    setup: Arc<Setup>,
    file: KeptFile,
    keys: Keys<Meminfo>,
    in_lxc: bool,
    zswap_enabled: bool,
    ram: Charts<Memory>,
    swap: Charts<Swap>,
    /// Those that only swap feeds.
    swapping: Charts<Meminfo>,
    charts: Charts<Meminfo>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let ram = env.table(&MEMORY).charts(Instance::default());
    let swap = env.table(&SWAP).charts(Instance::default());
    let swapping = env.table(&SWAPPING).charts(Instance::default());
    let charts = env.table(&CHARTS).charts(Instance::default());
    let zswap = env.host_path("/sys/module/zswap/parameters/enabled");
    let path = env.path("filename to monitor", "/proc/meminfo");
    Ok(Box::new(Collector {
        setup: env.setup.clone(),
        file: KeptFile::open(path)?,
        keys: Keys::new(KEYS),
        in_lxc: env.setup.shared.in_lxc,
        zswap_enabled: read_once(&zswap).is_ok_and(|text| text.trim() == "Y"),
        ram,
        swap,
        swapping,
        charts,
    }))
}

impl Module for Collector {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mut meminfo = Meminfo {
            zswap_enabled: self.zswap_enabled,
            ..Meminfo::default()
        };
        let text = self.file.read()?;
        self.keys
            .read_lines(&mut meminfo, text, &Separators::new(":"));

        let arc = self.setup.shared.zfs_shrinkable.get();
        self.ram.update(cx, &meminfo.memory(self.in_lxc, arc));
        if meminfo.swap_total > 0 {
            let used = meminfo.swap_total.saturating_sub(meminfo.swap_free);
            let swap = Swap {
                free: meminfo.swap_free.wrapping_mul(1024),
                used: used.wrapping_mul(1024),
            };
            self.swap.update(cx, &swap);
            self.swapping.update(cx, &meminfo);
        } else {
            // the swap was switched off
            self.swap.obsolete();
            self.swapping.obsolete();
        }
        self.charts.update(cx, &meminfo);
        Ok(())
    }
}
