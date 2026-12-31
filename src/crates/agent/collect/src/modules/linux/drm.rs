// SPDX-License-Identifier: GPL-3.0-or-later
//! `/sys/class/drm`: AMD GPUs. The cards and what can be read of them are found once; a value that cannot be read any more
//! is given up until the daemon starts again.

use std::{
    fs,
    path::{Path, PathBuf},
};

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Dim, Env, Failure, Instance, Module, ModuleDef, Separators, Start, Table,
    Value, dim, number, read_once, signed,
};

pub(super) const MODULE: ModuleDef = proc_module("/sys/class/drm", "drm", Start::Module(start));

/// Device id, revision and name on each line; `#` starts a comment.
const PRODUCTS: &str = include_str!("drm_amdgpu_ids.tsv");
const PRIORITY: i32 = 39000;
/// The line with this device id names the GPUs that are not listed.
const UNKNOWN: u64 = 0;

fn product_name(device: u64, revision: u64) -> &'static str {
    let lines = PRODUCTS.lines().filter(|line| !line.starts_with('#'));
    let products = lines.filter_map(|line| {
        let mut fields = line.split('\t');
        let device = crate::hex(fields.next()?);
        Some((device, crate::hex(fields.next()?), fields.next()?))
    });
    let mut unknown = "";
    for (listed, listed_revision, name) in products {
        if listed == UNKNOWN {
            unknown = name;
        } else if (listed, listed_revision) == (device, revision) {
            return name;
        }
    }
    unknown
}

/// Used and total bytes.
type Memory = (u64, u64);

const fn chart<S>(
    id: &'static str,
    context: &'static str,
    family: &'static str,
    title: &'static str,
    units: &'static str,
) -> ChartDef<S> {
    ChartDef {
        type_id: "amdgpu",
        id,
        context,
        family,
        title,
        units,
        priority: PRIORITY,
        ..ChartDef::LINE
    }
}

static UTILIZATION: [ChartDef<u64>; 1] = [ChartDef {
    dims: &[dim("utilization").absolute(|v: &u64| (*v).into())],
    ..chart(
        "gpu_utilization_{}",
        "amdgpu.gpu_utilization",
        "utilization",
        "GPU utilization",
        "percentage",
    )
}];
static MEMORY_UTILIZATION: [ChartDef<u64>; 1] = [ChartDef {
    dims: &[dim("utilization").absolute(|v: &u64| (*v).into())],
    ..chart(
        "gpu_mem_utilization_{}",
        "amdgpu.gpu_mem_utilization",
        "utilization",
        "GPU memory utilization",
        "percentage",
    )
}];
static CLOCK: [ChartDef<u64>; 1] = [ChartDef {
    dims: &[dim("frequency").absolute(|v: &u64| (*v).into())],
    ..chart(
        "gpu_clk_frequency_{}",
        "amdgpu.gpu_clk_frequency",
        "frequency",
        "GPU clock frequency",
        "MHz",
    )
}];
static MEMORY_CLOCK: [ChartDef<u64>; 1] = [ChartDef {
    dims: &[dim("frequency").absolute(|v: &u64| (*v).into())],
    ..chart(
        "gpu_mem_clk_frequency_{}",
        "amdgpu.gpu_mem_clk_frequency",
        "frequency",
        "GPU memory clock frequency",
        "MHz",
    )
}];

static SHARE: [Dim<Memory>; 1] = [dim("usage")
    .scale(1, 100)
    .absolute(|m: &Memory| Value::or_gap(m.0.wrapping_mul(10000).checked_div(m.1)))];
static BYTES: [Dim<Memory>; 2] = [
    dim("free").absolute(|m: &Memory| m.1.wrapping_sub(m.0).into()),
    dim("used").absolute(|m: &Memory| m.0.into()),
];

/// The share of a memory that is used, and its bytes.
const fn memory(
    share: (&'static str, &'static str, &'static str),
    bytes: (&'static str, &'static str, &'static str),
) -> [ChartDef<Memory>; 2] {
    [
        ChartDef {
            dims: &SHARE,
            ..chart(share.0, share.1, "memory_usage", share.2, "percentage")
        },
        ChartDef {
            priority: PRIORITY + 1,
            kind: ChartDef::<Memory>::STACKED.kind,
            dims: &BYTES,
            ..chart(bytes.0, bytes.1, "memory_usage", bytes.2, "bytes")
        },
    ]
}

static VRAM: [ChartDef<Memory>; 2] = memory(
    (
        "gpu_mem_vram_usage_perc_{}",
        "amdgpu.gpu_mem_vram_usage_perc",
        "VRAM memory usage percentage",
    ),
    (
        "gpu_mem_vram_usage_{}",
        "amdgpu.gpu_mem_vram_usage",
        "VRAM memory usage",
    ),
);
static VISIBLE_VRAM: [ChartDef<Memory>; 2] = memory(
    (
        "gpu_mem_vis_vram_usage_perc_{}",
        "amdgpu.gpu_mem_vis_vram_usage_perc",
        "visible VRAM memory usage percentage",
    ),
    (
        "gpu_mem_vis_vram_usage_{}",
        "amdgpu.gpu_mem_vis_vram_usage",
        "visible VRAM memory usage",
    ),
);
static GTT: [ChartDef<Memory>; 2] = memory(
    (
        "gpu_mem_gtt_usage_perc_{}",
        "amdgpu.gpu_mem_gtt_usage_perc",
        "GTT memory usage percentage",
    ),
    (
        "gpu_mem_gtt_usage_{}",
        "amdgpu.gpu_mem_gtt_usage",
        "GTT memory usage",
    ),
);

fn value(path: &Path) -> Option<u64> {
    read_once(path).ok().map(|text| number(text.trim()))
}

/// The frequency of the level that has the `*`; zero when none has, as on a card that sleeps.
fn frequency(path: &Path) -> Option<u64> {
    const WORDS: Separators = Separators::new("=|");
    let text = read_once(path).ok()?;
    let active = text.lines().find_map(|line| {
        let mut words = WORDS.words(line);
        match (words.next(), words.next(), words.next()) {
            // "1: 400Mhz *", or without the level
            (Some(_), Some(frequency), Some("*")) | (Some(frequency), Some("*"), None) => {
                Some(frequency)
            }
            _ => None,
        }
    });
    Some(active.map_or(0, |word| signed(word).cast_unsigned()))
}

enum Metric {
    Number(PathBuf, Charts<u64>),
    Clock(PathBuf, Charts<u64>),
    Memory(PathBuf, u64, Charts<Memory>),
}

impl Metric {
    /// False when it cannot be read any more.
    fn update(&mut self, cx: &Cx<'_>) -> bool {
        match self {
            Self::Number(path, charts) => value(path).map(|v| charts.update(cx, &v)).is_some(),
            Self::Clock(path, charts) => frequency(path).map(|v| charts.update(cx, &v)).is_some(),
            Self::Memory(path, total, charts) => value(path)
                .filter(|_| *total != 0)
                .map(|used| charts.update(cx, &(used, *total)))
                .is_some(),
        }
    }
    fn obsolete(&mut self) {
        match self {
            Self::Number(_, charts) | Self::Clock(_, charts) => charts.obsolete(),
            Self::Memory(_, _, charts) => charts.obsolete(),
        }
    }
}

struct Tables {
    numbers: [(&'static str, Table<u64>); 2],
    clocks: [(&'static str, Table<u64>); 2],
    memories: [(&'static str, Table<Memory>); 3],
}

struct Card {
    metrics: Vec<Metric>,
}

impl Card {
    /// None when it is not a GPU of the driver, or does not say which. `priority` counts the charts of all cards.
    fn new(tables: &Tables, dir: &Path, card: &str, priority: &mut i32) -> Option<Self> {
        let device = dir.join("device");
        let uevent = read_once(&device.join("uevent")).ok()?;
        let is_amdgpu = |line| Separators::SPACE.first(line) == Some(["DRIVER=amdgpu"]);
        if !uevent.lines().any(is_amdgpu) {
            return None;
        }
        // "0x73bf"
        let id = |file: &str| {
            let text = read_once(&device.join(file)).ok()?;
            let text = text.trim();
            let hexadecimal = text.strip_prefix("0x").map(crate::hex);
            (!text.is_empty()).then(|| hexadecimal.unwrap_or_else(|| number(text)))
        };
        let name = product_name(id("device")?, id("revision")?);
        let instance = |priority: i32| {
            Instance::new(format!("{name}_{card}"))
                .priority(priority)
                .label("product_name", name)
        };
        // each chart has the next priority
        let mut next = |charts: i32| {
            let offset = *priority;
            *priority += charts;
            instance(offset)
        };

        let mut metrics = Vec::new();
        for (file, table) in &tables.numbers {
            let path = device.join(file);
            if value(&path).is_some() {
                metrics.push(Metric::Number(path, table.charts(next(1))));
            }
        }
        for (file, table) in &tables.clocks {
            let path = device.join(file);
            if frequency(&path).is_some() {
                metrics.push(Metric::Clock(path, table.charts(next(1))));
            }
        }
        for (memory, table) in &tables.memories {
            let used = device.join(format!("mem_info_{memory}_used"));
            let total = value(&device.join(format!("mem_info_{memory}_total")));
            if let (Some(_), Some(total)) = (value(&used), total) {
                metrics.push(Metric::Memory(used, total, table.charts(next(2))));
            }
        }
        Some(Self { metrics })
    }
}

struct Drm {
    cards: Vec<Card>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("directory to monitor", "/sys/class/drm");
    let tables = Tables {
        numbers: [
            ("gpu_busy_percent", env.table(&UTILIZATION)),
            ("mem_busy_percent", env.table(&MEMORY_UTILIZATION)),
        ],
        clocks: [
            ("pp_dpm_sclk", env.table(&CLOCK)),
            ("pp_dpm_mclk", env.table(&MEMORY_CLOCK)),
        ],
        memories: [
            ("vram", env.table(&VRAM)),
            ("vis_vram", env.table(&VISIBLE_VRAM)),
            ("gtt", env.table(&GTT)),
        ],
    };
    let mut priority = 0;
    let mut cards = Vec::new();
    for entry in fs::read_dir(&path).map_err(Failure::disable)?.flatten() {
        // "card0", not the connectors as "card0-DP-1"
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with("card")
            && !name.contains('-')
            && entry.file_type().is_ok_and(|kind| kind.is_symlink())
        {
            cards.extend(Card::new(&tables, &entry.path(), &name, &mut priority));
        }
    }
    if cards.iter().all(|card| card.metrics.is_empty()) {
        return Err(Failure::disable("no AMD GPU"));
    }
    Ok(Box::new(Drm { cards }))
}

impl Module for Drm {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        for card in &mut self.cards {
            card.metrics.retain_mut(|metric| {
                let read = metric.update(cx);
                if !read {
                    metric.obsolete();
                }
                read
            });
        }
        self.cards.retain(|card| !card.metrics.is_empty());
        if self.cards.is_empty() {
            return Err(Failure::disable("no AMD GPU can be read"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_products_is_whole() {
        let lines: Vec<_> = PRODUCTS.lines().filter(|l| !l.starts_with('#')).collect();
        // as many as the table of the C daemon has
        assert_eq!(lines.len(), 488);
        for line in &lines {
            assert_eq!(line.split('\t').count(), 3, "{line}");
        }
        assert_eq!(product_name(0x1309, 0), "AMD Radeon R7 Graphics");
        assert_eq!(product_name(0x1309, 0xff), "unknown AMD GPU");
    }
}
