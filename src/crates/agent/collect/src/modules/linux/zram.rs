// SPDX-License-Identifier: GPL-3.0-or-later
//! `/sys/block/zram*/mm_stat`: compressed disks in memory.

use std::fs;

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators, Start,
    Table, Value, dim, number, read_once,
};

pub(super) const MODULE: ModuleDef = proc_module("/sys/block/zram", "zram", Start::Module(start));

/// The first numbers of `mm_stat`, in bytes.
#[derive(Clone, Copy)]
struct Zram {
    original: u64,
    compressed: u64,
    used: u64,
}

impl Zram {
    fn parse(text: &str) -> Option<Self> {
        // newer kernels have more numbers; that of CentOS 7 has six
        let [original, compressed, used] = Separators::SPACE.first(text.lines().next()?)?;
        Some(Self {
            original: number(original),
            compressed: number(compressed),
            used: number(used),
        })
    }
    /// Original to compressed, in hundredths; 1 when nothing is stored.
    fn ratio(&self) -> u64 {
        let ratio = self
            .original
            .saturating_mul(100)
            .checked_div(self.compressed);
        ratio.unwrap_or(100)
    }
    /// Compressed to used, in millionths; all of it when nothing is used.
    fn efficiency(&self) -> u64 {
        let efficiency = self
            .compressed
            .saturating_mul(1_000_000)
            .checked_div(self.used);
        efficiency.unwrap_or(1_000_000)
    }
}

const MIB: i32 = 1024 * 1024;

fn difference(a: u64, b: u64) -> Value {
    Value::Is(a.wrapping_sub(b).cast_signed())
}

static CHARTS: [ChartDef<Zram>; 4] = [
    ChartDef {
        type_id: "mem",
        id: "zram_usage.{}",
        context: "mem.zram_usage",
        family: "zram",
        title: "ZRAM Memory Usage",
        units: "MiB",
        priority: 1600,
        dims: &[
            dim("compressed")
                .scale(1, MIB)
                .absolute(|z: &Zram| z.compressed.into()),
            dim("metadata")
                .scale(1, MIB)
                .absolute(|z: &Zram| difference(z.used, z.compressed)),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "mem",
        id: "zram_savings.{}",
        context: "mem.zram_savings",
        family: "zram",
        title: "ZRAM Memory Savings",
        units: "MiB",
        priority: 1601,
        dims: &[
            dim("savings")
                .scale(1, MIB)
                .absolute(|z: &Zram| difference(z.compressed, z.original)),
            dim("original")
                .scale(1, MIB)
                .absolute(|z: &Zram| z.original.into()),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "mem",
        id: "zram_ratio.{}",
        context: "mem.zram_ratio",
        family: "zram",
        title: "ZRAM Compression Ratio (original to compressed)",
        units: "ratio",
        priority: 1602,
        dims: &[dim("ratio")
            .scale(1, 100)
            .absolute(|z: &Zram| z.ratio().into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "mem",
        id: "zram_efficiency.{}",
        context: "mem.zram_efficiency",
        family: "zram",
        title: "ZRAM Efficiency",
        units: "percentage",
        priority: 1603,
        dims: &[dim("percent")
            .scale(1, 10000)
            .absolute(|z: &Zram| z.efficiency().into())],
        ..ChartDef::LINE
    },
];

struct Disk {
    file: KeptFile,
    charts: Charts<Zram>,
}

struct Collector {
    disks: Vec<Disk>,
}

/// The driver is there when it has a major number.
fn has_driver(env: &Env) -> bool {
    let devices = read_once(&env.host_path("/proc/devices")).unwrap_or_default();
    let is_zram = |line| {
        Separators::SPACE
            .first(line)
            .is_some_and(|[major, name]| name == "zram" && number(major) > 0)
    };
    devices.lines().any(is_zram)
}

/// The disks there are when the daemon starts.
fn disks(env: &Env, table: &Table<Zram>) -> Vec<Disk> {
    let block = env.host_path("/sys/block");
    let mut names: Vec<_> = fs::read_dir(&block)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    let disk = |name: &String| {
        Some(Disk {
            file: KeptFile::open(block.join(name).join("mm_stat")).ok()?,
            charts: table.charts(Instance::new(name).type_id("mem").label("device", name)),
        })
    };
    names.iter().filter_map(disk).collect()
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let table = env.table(&CHARTS);
    let disks = if has_driver(env) {
        disks(env, &table)
    } else {
        Vec::new()
    };
    if disks.is_empty() {
        return Err(Failure::disable("no zram disks"));
    }
    Ok(Box::new(Collector { disks }))
}

impl Module for Collector {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        self.disks.retain_mut(|disk| {
            let zram = disk.file.read().ok().and_then(Zram::parse);
            match zram {
                Some(zram) => disk.charts.update(cx, &zram),
                None => disk.charts.obsolete(),
            }
            zram.is_some()
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_numbers_of_old_and_new_kernels() {
        // CentOS 7, Ubuntu 18.04
        for text in [
            "    4096       78    12288        0    12288        0\n",
            "4096 78 12288 0 12288 0 0\n",
        ] {
            let zram = Zram::parse(text).map(|z| [z.original, z.compressed, z.used]);
            assert_eq!(zram, Some([4096, 78, 12288]), "{text}");
        }
    }
}
