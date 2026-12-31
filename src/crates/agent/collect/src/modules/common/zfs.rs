// SPDX-License-Identifier: GPL-3.0-or-later
//! The cache of ZFS: what its counters are and the charts over them. Each system reads the counters in its own way.

use crate::{ChartDef, Key, Value, dim};

/// The fields that the charts use, named as the keys of the file.
macro_rules! arcstats {
    ($($key:ident),* $(,)?) => {
        #[derive(Default)]
        pub(in crate::modules) struct Arcstats {
            /// There is a second level cache.
            pub l2: bool,
            /// Of the operations on memory only the throttled ones are shown.
            pub throttled_only: bool,
            $(pub $key: u64,)*
        }
        pub(in crate::modules) static KEYS: &[Key<Arcstats>] = &[$((stringify!($key), |a, value| a.$key = value),)*];
    };
}

impl Arcstats {
    fn unless_throttled_only(&self, value: u64) -> Value {
        Value::or_absent((!self.throttled_only).then_some(value))
    }
    /// What a system without a second level cache does not have.
    fn on_l2(&self, value: u64) -> Value {
        Value::or_absent(self.l2.then_some(value))
    }
    fn aread(&self) -> u64 {
        self.hits.wrapping_add(self.misses)
    }
    fn dhit(&self) -> u64 {
        self.demand_data_hits
            .wrapping_add(self.demand_metadata_hits)
    }
    fn dmiss(&self) -> u64 {
        self.demand_data_misses
            .wrapping_add(self.demand_metadata_misses)
    }
    fn dread(&self) -> u64 {
        self.dhit().wrapping_add(self.dmiss())
    }
    fn phit(&self) -> u64 {
        self.prefetch_data_hits
            .wrapping_add(self.prefetch_metadata_hits)
    }
    fn pmiss(&self) -> u64 {
        self.prefetch_data_misses
            .wrapping_add(self.prefetch_metadata_misses)
    }
    fn pread(&self) -> u64 {
        self.phit().wrapping_add(self.pmiss())
    }
    fn mhit(&self) -> u64 {
        self.prefetch_metadata_hits
            .wrapping_add(self.demand_metadata_hits)
    }
    fn mmiss(&self) -> u64 {
        self.prefetch_metadata_misses
            .wrapping_add(self.demand_metadata_misses)
    }
    fn mread(&self) -> u64 {
        self.mhit().wrapping_add(self.mmiss())
    }
    fn l2hit(&self) -> u64 {
        self.l2_hits
    }
    fn l2miss(&self) -> u64 {
        self.l2_misses
    }
    fn l2read(&self) -> u64 {
        self.l2_hits.wrapping_add(self.l2_misses)
    }
    fn real_hits(&self) -> u64 {
        self.mfu_hits.wrapping_add(self.mru_hits)
    }
    fn real_misses(&self) -> u64 {
        self.aread().wrapping_sub(self.real_hits())
    }
    /// The target size of the recently used part. Up to OpenZFS 2.1 the file has it, as `p`. Since 2.2 it has fractions
    /// of 2^32: the part of the target that is for metadata (`meta`), and the parts of data (`pd`) and of metadata (`pm`)
    /// that are for what was used recently.
    pub(in crate::modules) fn mru_size(&self) -> u64 {
        const ONE: u128 = 1 << 32;
        if self.p > 0 {
            return self.p;
        }
        let meta = u128::from(self.meta).min(ONE);
        let data = u128::from(self.pd).min(ONE) * (ONE - meta);
        let metadata = u128::from(self.pm).min(ONE) * meta;
        let target = u128::from(self.c) * (data + metadata);
        u64::try_from(target >> 64).unwrap_or(u64::MAX)
    }
    /// What the recently used part leaves of the cache, or of its target when that is larger.
    pub(in crate::modules) fn mfu_size(&self) -> u64 {
        self.size.max(self.c).wrapping_sub(self.mru_size())
    }
}

const fn zfs(base: ChartDef<Arcstats>) -> ChartDef<Arcstats> {
    ChartDef {
        type_id: "zfs",
        ..base
    }
}

arcstats! {
    hits, misses, demand_data_hits, demand_data_misses, demand_metadata_hits, demand_metadata_misses, prefetch_data_hits, prefetch_data_misses, prefetch_metadata_hits, prefetch_metadata_misses, mru_hits, mru_ghost_hits, mfu_hits, mfu_ghost_hits, deleted, mutex_miss, evict_skip, hash_elements, hash_elements_max, hash_collisions, hash_chains, hash_chain_max, p, pd, pm, meta, c, c_min, c_max, size, l2_hits, l2_misses, l2_read_bytes, l2_write_bytes, l2_size, l2_asize, memory_throttle_count, memory_direct_count, memory_indirect_count,
}

pub(in crate::modules) static CHARTS: [ChartDef<Arcstats>; 26] = [
    ChartDef {
        id: "arc_size",
        family: "size",
        title: "ZFS ARC Size",
        units: "MiB",
        priority: 2500,
        dims: &[
            dim("size")
                .named("arcsz")
                .scale(1, 1048576)
                .absolute(|a| a.size.into()),
            dim("target").scale(1, 1048576).absolute(|a| a.c.into()),
            dim("min")
                .named("min (hard limit)")
                .scale(1, 1048576)
                .absolute(|a| a.c_min.into()),
            dim("max")
                .named("max (high water)")
                .scale(1, 1048576)
                .absolute(|a| a.c_max.into()),
        ],
        ..zfs(ChartDef::AREA)
    },
    ChartDef {
        id: "l2_size",
        family: "size",
        title: "ZFS L2 ARC Size",
        units: "MiB",
        priority: 2500,
        dims: &[
            dim("actual")
                .scale(1, 1048576)
                .absolute(|a| a.on_l2(a.l2_asize)),
            dim("size")
                .scale(1, 1048576)
                .absolute(|a| a.on_l2(a.l2_size)),
        ],
        ..zfs(ChartDef::AREA)
    },
    ChartDef {
        id: "reads",
        family: "accesses",
        title: "ZFS Reads",
        units: "reads/s",
        priority: 2510,
        dims: &[
            dim("areads").named("arc").incremental(|a| a.aread().into()),
            dim("dreads")
                .named("demand")
                .incremental(|a| a.dread().into()),
            dim("preads")
                .named("prefetch")
                .incremental(|a| a.pread().into()),
            dim("mreads")
                .named("metadata")
                .incremental(|a| a.mread().into()),
            dim("l2reads")
                .named("l2")
                .incremental(|a| a.on_l2(a.l2read())),
        ],
        ..zfs(ChartDef::AREA)
    },
    ChartDef {
        id: "bytes",
        family: "accesses",
        title: "ZFS ARC L2 Read/Write Rate",
        units: "KiB/s",
        priority: 2700,
        dims: &[
            dim("read")
                .scale(1, 1024)
                .incremental(|a| a.on_l2(a.l2_read_bytes)),
            dim("write")
                .scale(-1, 1024)
                .incremental(|a| a.on_l2(a.l2_write_bytes)),
        ],
        ..zfs(ChartDef::AREA)
    },
    ChartDef {
        id: "hits",
        family: "efficiency",
        title: "ZFS ARC Hits",
        units: "percentage",
        priority: 2520,
        dims: &[
            dim("hits").percent_of_incremental(|a| a.hits.into()),
            dim("misses").percent_of_incremental(|a| a.misses.into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "hits_rate",
        family: "efficiency",
        title: "ZFS ARC Hits Rate",
        units: "events/s",
        priority: 2521,
        dims: &[
            dim("hits").incremental(|a| a.hits.into()),
            dim("misses").incremental(|a| a.misses.into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "dhits",
        family: "efficiency",
        title: "ZFS Demand Hits",
        units: "percentage",
        priority: 2530,
        dims: &[
            dim("hits").percent_of_incremental(|a| a.dhit().into()),
            dim("misses").percent_of_incremental(|a| a.dmiss().into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "dhits_rate",
        family: "efficiency",
        title: "ZFS Demand Hits Rate",
        units: "events/s",
        priority: 2531,
        dims: &[
            dim("hits").incremental(|a| a.dhit().into()),
            dim("misses").incremental(|a| a.dmiss().into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "phits",
        family: "efficiency",
        title: "ZFS Prefetch Hits",
        units: "percentage",
        priority: 2560,
        dims: &[
            dim("hits").percent_of_incremental(|a| a.phit().into()),
            dim("misses").percent_of_incremental(|a| a.pmiss().into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "phits_rate",
        family: "efficiency",
        title: "ZFS Prefetch Hits Rate",
        units: "events/s",
        priority: 2561,
        dims: &[
            dim("hits").incremental(|a| a.phit().into()),
            dim("misses").incremental(|a| a.pmiss().into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "mhits",
        family: "efficiency",
        title: "ZFS Metadata Hits",
        units: "percentage",
        priority: 2570,
        dims: &[
            dim("hits").percent_of_incremental(|a| a.mhit().into()),
            dim("misses").percent_of_incremental(|a| a.mmiss().into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "mhits_rate",
        family: "efficiency",
        title: "ZFS Metadata Hits Rate",
        units: "events/s",
        priority: 2571,
        dims: &[
            dim("hits").incremental(|a| a.mhit().into()),
            dim("misses").incremental(|a| a.mmiss().into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "l2hits",
        family: "efficiency",
        title: "ZFS L2 Hits",
        units: "percentage",
        priority: 2580,
        dims: &[
            dim("hits").percent_of_incremental(|a| a.on_l2(a.l2hit())),
            dim("misses").percent_of_incremental(|a| a.on_l2(a.l2miss())),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "l2hits_rate",
        family: "efficiency",
        title: "ZFS L2 Hits Rate",
        units: "events/s",
        priority: 2581,
        dims: &[
            dim("hits").incremental(|a| a.on_l2(a.l2hit())),
            dim("misses").incremental(|a| a.on_l2(a.l2miss())),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "list_hits",
        family: "efficiency",
        title: "ZFS List Hits",
        units: "hits/s",
        priority: 2600,
        dims: &[
            dim("mfu").incremental(|a| a.mfu_hits.into()),
            dim("mfug")
                .named("mfu ghost")
                .incremental(|a| a.mfu_ghost_hits.into()),
            dim("mru").incremental(|a| a.mru_hits.into()),
            dim("mrug")
                .named("mru ghost")
                .incremental(|a| a.mru_ghost_hits.into()),
        ],
        ..zfs(ChartDef::AREA)
    },
    ChartDef {
        id: "arc_size_breakdown",
        family: "efficiency",
        title: "ZFS ARC Size Breakdown",
        units: "percentage",
        priority: 2520,
        dims: &[
            dim("recent").percent_of_absolute(|a| a.mru_size().into()),
            dim("frequent").percent_of_absolute(|a| a.mfu_size().into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "memory_ops",
        family: "operations",
        title: "ZFS Memory Operations",
        units: "operations/s",
        priority: 2523,
        dims: &[
            dim("direct").incremental(|a| a.unless_throttled_only(a.memory_direct_count)),
            dim("throttled").incremental(|a| a.memory_throttle_count.into()),
            dim("indirect").incremental(|a| a.unless_throttled_only(a.memory_indirect_count)),
        ],
        ..zfs(ChartDef::LINE)
    },
    ChartDef {
        id: "important_ops",
        family: "operations",
        title: "ZFS Important Operations",
        units: "operations/s",
        priority: 2522,
        dims: &[
            dim("eskip")
                .named("evict skip")
                .incremental(|a| a.evict_skip.into()),
            dim("deleted").incremental(|a| a.deleted.into()),
            dim("mtxmis")
                .named("mutex miss")
                .incremental(|a| a.mutex_miss.into()),
            dim("hash_collisions")
                .named("hash collisions")
                .incremental(|a| a.hash_collisions.into()),
        ],
        ..zfs(ChartDef::LINE)
    },
    ChartDef {
        id: "actual_hits",
        family: "efficiency",
        title: "ZFS Actual Cache Hits",
        units: "percentage",
        priority: 2519,
        dims: &[
            dim("hits").percent_of_incremental(|a| a.real_hits().into()),
            dim("misses").percent_of_incremental(|a| a.real_misses().into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "actual_hits_rate",
        family: "efficiency",
        title: "ZFS Actual Cache Hits Rate",
        units: "events/s",
        priority: 2520,
        dims: &[
            dim("hits").incremental(|a| a.real_hits().into()),
            dim("misses").incremental(|a| a.real_misses().into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "demand_data_hits",
        family: "efficiency",
        title: "ZFS Data Demand Efficiency",
        units: "percentage",
        priority: 2540,
        dims: &[
            dim("hits").percent_of_incremental(|a| a.demand_data_hits.into()),
            dim("misses").percent_of_incremental(|a| a.demand_data_misses.into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "demand_data_hits_rate",
        family: "efficiency",
        title: "ZFS Data Demand Efficiency Rate",
        units: "events/s",
        priority: 2541,
        dims: &[
            dim("hits").incremental(|a| a.demand_data_hits.into()),
            dim("misses").incremental(|a| a.demand_data_misses.into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "prefetch_data_hits",
        family: "efficiency",
        title: "ZFS Data Prefetch Efficiency",
        units: "percentage",
        priority: 2550,
        dims: &[
            dim("hits").percent_of_incremental(|a| a.prefetch_data_hits.into()),
            dim("misses").percent_of_incremental(|a| a.prefetch_data_misses.into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "prefetch_data_hits_rate",
        family: "efficiency",
        title: "ZFS Data Prefetch Efficiency Rate",
        units: "events/s",
        priority: 2551,
        dims: &[
            dim("hits").incremental(|a| a.prefetch_data_hits.into()),
            dim("misses").incremental(|a| a.prefetch_data_misses.into()),
        ],
        ..zfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "hash_elements",
        family: "hashes",
        title: "ZFS ARC Hash Elements",
        units: "elements",
        priority: 2800,
        dims: &[
            dim("current").absolute(|a| a.hash_elements.into()),
            dim("max").absolute(|a| a.hash_elements_max.into()),
        ],
        ..zfs(ChartDef::LINE)
    },
    ChartDef {
        id: "hash_chains",
        family: "hashes",
        title: "ZFS ARC Hash Chains",
        units: "chains",
        priority: 2810,
        dims: &[
            dim("current").absolute(|a| a.hash_chains.into()),
            dim("max").absolute(|a| a.hash_chain_max.into()),
        ],
        ..zfs(ChartDef::LINE)
    },
];
