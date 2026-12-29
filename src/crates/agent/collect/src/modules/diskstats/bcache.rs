// SPDX-License-Identifier: GPL-3.0-or-later
//! A disk that bcache makes: `/sys/block/X/bcache`.

use std::path::{Path, PathBuf};

use crate::{
    ChartDef, Charts, Cx, Every, Instance, Key, Keys, Separators, Table, Tick, Value, dim, number,
    read_once,
};

/// What the files say. What cannot be read is zero.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Stats {
    dirty_bytes: u64,
    writeback_bytes: u64,
    congested_bytes: u64,
    available_percent: u64,
    hit_ratio_5min: u64,
    hit_ratio_hour: u64,
    hit_ratio_day: u64,
    hit_ratio_ever: u64,
    hits: u64,
    misses: u64,
    collisions: u64,
    bypass_hits: u64,
    bypass_misses: u64,
    readaheads: u64,
    read_races: u64,
    io_errors: u64,
}

/// Percentages of the buckets of the cache.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Allocations {
    unused: u64,
    clean: u64,
    dirty: u64,
    metadata: u64,
}

/// A number with a unit of 1024, as `12.5M`.
fn with_unit(text: &str) -> u64 {
    let text = text.trim();
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
        .unwrap_or(text.len());
    let (value, unit) = text.split_at(end);
    let power = match unit.chars().next() {
        Some('k') => 1,
        Some('M') => 2,
        Some('G') => 3,
        Some('T') => 4,
        _ => 0,
    };
    // a cast saturates, so what is negative is zero
    (crate::decimal(value) * 1024f64.powi(power)) as u64
}

type Field = (&'static str, fn(&str) -> u64, fn(&mut Stats, u64));

const FILES: [Field; 16] = [
    ("cache/congested", with_unit, |s, v| s.congested_bytes = v),
    ("readahead", with_unit, |s, v| s.readaheads = v),
    ("cache/internal/cache_read_races", number, |s, v| {
        s.read_races = v
    }),
    ("cache/cache0/io_errors", number, |s, v| s.io_errors = v),
    ("dirty_data", with_unit, |s, v| s.dirty_bytes = v),
    ("writeback_rate", with_unit, |s, v| s.writeback_bytes = v),
    ("cache/cache_available_percent", number, |s, v| {
        s.available_percent = v
    }),
    ("stats_total/cache_hits", number, |s, v| s.hits = v),
    ("stats_five_minute/cache_hit_ratio", number, |s, v| {
        s.hit_ratio_5min = v
    }),
    ("stats_hour/cache_hit_ratio", number, |s, v| {
        s.hit_ratio_hour = v
    }),
    ("stats_day/cache_hit_ratio", number, |s, v| {
        s.hit_ratio_day = v
    }),
    ("stats_total/cache_hit_ratio", number, |s, v| {
        s.hit_ratio_ever = v
    }),
    ("stats_total/cache_misses", number, |s, v| s.misses = v),
    ("stats_total/cache_bypass_hits", number, |s, v| {
        s.bypass_hits = v
    }),
    ("stats_total/cache_bypass_misses", number, |s, v| {
        s.bypass_misses = v
    }),
    ("stats_total/cache_miss_collisions", number, |s, v| {
        s.collisions = v
    }),
];

// only one cache is supported by bcache
const PRIORITY_STATS: &str = "cache/cache0/priority_stats";

const ALLOCATION_KEYS: &[Key<Allocations>] = &[
    ("Unused", |a, v| a.unused = v),
    ("Clean", |a, v| a.clean = v),
    ("Dirty", |a, v| a.dirty = v),
    ("Metadata", |a, v| a.metadata = v),
];

const CHART: ChartDef<Stats> = ChartDef {
    id: "{}",
    family: "{}",
    ..ChartDef::LINE
};

pub(super) static STATS: [ChartDef<Stats>; 7] = [
    ChartDef {
        type_id: "disk_bcache_hit_ratio",
        context: "disk.bcache_hit_ratio",
        title: "BCache Cache Hit Ratio",
        units: "percentage",
        priority: 2120,
        dims: &[
            dim("5min").absolute(|s: &Stats| s.hit_ratio_5min.into()),
            dim("1hour").absolute(|s: &Stats| s.hit_ratio_hour.into()),
            dim("1day").absolute(|s: &Stats| s.hit_ratio_day.into()),
            dim("ever").absolute(|s: &Stats| s.hit_ratio_ever.into()),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_bcache_rates",
        context: "disk.bcache_rates",
        title: "BCache Rates",
        units: "KiB/s",
        priority: 2121,
        kind: nd_base::ChartType::Area,
        dims: &[
            dim("congested")
                .scale(1, 1024)
                .absolute(|s: &Stats| s.congested_bytes.into()),
            dim("writeback")
                .scale(-1, 1024)
                .absolute(|s: &Stats| s.writeback_bytes.into()),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_bcache_size",
        context: "disk.bcache_size",
        title: "BCache Cache Sizes",
        units: "MiB",
        priority: 2122,
        kind: nd_base::ChartType::Area,
        dims: &[dim("dirty")
            .scale(1, 1024 * 1024)
            .absolute(|s: &Stats| s.dirty_bytes.into())],
        ..CHART
    },
    ChartDef {
        type_id: "disk_bcache_usage",
        context: "disk.bcache_usage",
        title: "BCache Cache Usage",
        units: "percentage",
        priority: 2123,
        kind: nd_base::ChartType::Area,
        dims: &[dim("avail").absolute(|s: &Stats| s.available_percent.into())],
        ..CHART
    },
    ChartDef {
        type_id: "disk_bcache_cache_read_races",
        context: "disk.bcache_cache_read_races",
        title: "BCache Cache Read Races",
        units: "operations/s",
        priority: 2126,
        dims: &[
            dim("races").incremental(|s: &Stats| s.read_races.into()),
            dim("errors").incremental(|s: &Stats| s.io_errors.into()),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_bcache",
        context: "disk.bcache",
        title: "BCache Cache I/O Operations",
        units: "operations/s",
        priority: 2124,
        dims: &[
            dim("hits").incremental(|s: &Stats| s.hits.into()),
            dim("misses")
                .scale(-1, 1)
                .incremental(|s: &Stats| s.misses.into()),
            dim("collisions")
                .scale(-1, 1)
                .incremental(|s: &Stats| s.collisions.into()),
            dim("readaheads").incremental(|s: &Stats| s.readaheads.into()),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_bcache_bypass",
        context: "disk.bcache_bypass",
        title: "BCache Cache Bypass I/O Operations",
        units: "operations/s",
        priority: 2125,
        dims: &[
            dim("hits").incremental(|s: &Stats| s.bypass_hits.into()),
            dim("misses")
                .scale(-1, 1)
                .incremental(|s: &Stats| s.bypass_misses.into()),
        ],
        ..CHART
    },
];

/// `100 - others`.
fn undefined(a: &Allocations) -> Value {
    Value::from(
        100u64
            .saturating_sub(a.unused)
            .saturating_sub(a.clean)
            .saturating_sub(a.dirty)
            .saturating_sub(a.metadata),
    )
}

pub(super) static ALLOCATIONS: [ChartDef<Allocations>; 1] = [ChartDef {
    type_id: "disk_bcache_cache_alloc",
    id: "{}",
    context: "disk.bcache_cache_alloc",
    family: "{}",
    title: "BCache Cache Allocations",
    units: "percentage",
    priority: 2120,
    dims: &[
        dim("unused").absolute(|a: &Allocations| a.unused.into()),
        dim("dirty").absolute(|a: &Allocations| a.dirty.into()),
        dim("clean").absolute(|a: &Allocations| a.clean.into()),
        dim("metadata").absolute(|a: &Allocations| a.metadata.into()),
        dim("undefined").absolute(undefined),
    ],
    ..ChartDef::STACKED
}];

pub(super) struct Bcache {
    /// Those that could be read when the disk was found.
    files: Vec<(PathBuf, &'static Field)>,
    priority_stats: Option<PathBuf>,
    /// Seconds between two reads of the priority stats; zero never reads them.
    every_seconds: u32,
    every: Every,
    keys: Keys<Allocations>,
    stats: Charts<Stats>,
    allocations: Charts<Allocations>,
}

fn readable(path: PathBuf) -> Option<PathBuf> {
    if std::fs::File::open(&path).is_ok() {
        return Some(path);
    }
    tracing::error!("bcache file '{}' cannot be read", path.display());
    None
}

impl Bcache {
    pub fn new(
        dir: &Path,
        every_seconds: u32,
        stats: &Table<Stats>,
        allocations: &Table<Allocations>,
        instance: &Instance,
    ) -> Self {
        let files = FILES.iter();
        Self {
            files: files
                .filter_map(|field| Some((readable(dir.join(field.0))?, field)))
                .collect(),
            priority_stats: readable(dir.join(PRIORITY_STATS)),
            every_seconds,
            every: Every::new(every_seconds),
            keys: Keys::new(ALLOCATION_KEYS),
            stats: stats.charts(instance.clone()),
            allocations: allocations.charts(instance.clone()),
        }
    }

    pub fn update(&mut self, cx: &Cx<'_>) {
        let mut stats = Stats::default();
        for (path, (_, parse, set)) in &self.files {
            if let Ok(text) = read_once(path) {
                set(&mut stats, parse(text.trim()));
            }
        }
        if self.every_seconds > 0
            && self.every.due(&cx.tick)
            && let Some(Ok(text)) = self.priority_stats.as_deref().map(read_once)
        {
            const WORDS: Separators = Separators::new(":%[]");
            let mut allocations = Allocations::default();
            self.keys.read_lines(&mut allocations, &text, &WORDS);
            let update_every = self.every_seconds;
            let tick = Tick {
                update_every,
                ..cx.tick
            };
            self.allocations.update(&Cx { tick, ..*cx }, &allocations);
        }
        self.stats.update(cx, &stats);
    }

    pub fn obsolete(&mut self) {
        self.stats.obsolete();
        self.allocations.obsolete();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_with_units() {
        for (text, expected) in [
            ("0", 0),
            ("12", 12),
            ("1.5k\n", 1536),
            ("2M", 2 << 20),
            ("1.0G", 1 << 30),
            ("1T", 1 << 40),
            ("-4.0k", 0),
            ("", 0),
        ] {
            assert_eq!(super::with_unit(text), expected, "{text}");
        }
    }
}
