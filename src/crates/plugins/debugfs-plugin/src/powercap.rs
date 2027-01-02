// SPDX-License-Identifier: GPL-3.0-or-later
//! The power that the RAPL zones of Intel processors use, from their energy counters.
//!
//! `/sys/devices/virtual/powercap/intel-rapl/intel-rapl:0` is a zone (a package), `intel-rapl:0:0` below it a subzone (cores,
//! memory...). Each zone has a chart of its own power and one with the power of its subzones. The zones are found once.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nd_plugin::{
    Attribute, ChartDef, Charts, Cx, DynChart, DynTable, Env, Failure, Instance, Module, ModuleDef,
    Start, Value, dim, dyn_dim, read_once,
};

use crate::Shared;

const DIRECTORY: &str = "/sys/devices/virtual/powercap";

pub const MODULE: ModuleDef<Shared> = ModuleDef {
    module: "intel_rapl",
    ..ModuleDef::new("debugfs.plugin", DIRECTORY, Start::Module(start))
};

static ZONE: [ChartDef<Option<u64>>; 1] = [ChartDef {
    type_id: "cpu",
    id: "powercap_intel_rapl_zone_{}",
    context: "cpu.powercap_intel_rapl_zone",
    family: "powercap",
    title: "Intel RAPL Zone Power Consumption",
    units: "Watts",
    priority: 1007,
    // microjoules, so microjoules per second
    dims: &[dim("power")
        .scale(1, 1_000_000)
        .incremental(|energy: &Option<u64>| Value::or_gap(*energy))],
    ..ChartDef::LINE
}];

static SUBZONES: ChartDef<()> = ChartDef {
    type_id: "cpu",
    id: "powercap_intel_rapl_subzones_{}",
    context: "cpu.powercap_intel_rapl_subzones",
    family: "powercap",
    title: "Intel RAPL Subzones Power Consumption",
    units: "Watts",
    priority: 1008,
    ..ChartDef::LINE
};

/// No zone uses more. In microjoules a second.
const MOST_POWER: f64 = 5_000e6;

/// An energy counter that starts again at zero when it passes `range`, made into one that only grows.
struct Counter {
    file: Attribute,
    range: u64,
    /// The last value, and when it was read.
    last: Option<(u64, Duration)>,
    /// What the file does not count: the ranges that it passed, and what resets took from it.
    offset: u64,
}

impl Counter {
    /// `None`: no sample now.
    fn read(&mut self, cx: &Cx<'_>) -> Option<u64> {
        // what is not a number must not look like a counter that started again
        let parse = |text: &str| text.parse::<u64>().ok();
        let at = cx.tick.uptime;
        let now = self.file.read(at, parse)??;
        if let Some((last, then)) = self.last.replace((now, at))
            && now < last
        {
            let seconds = at.saturating_sub(then).as_secs_f64().max(1.0);
            let used = self.range.saturating_sub(last).saturating_add(now);
            let passed_the_end = last > self.range / 2
                && now < self.range / 2
                && used as f64 <= MOST_POWER * seconds;
            if !passed_the_end {
                // a reset: go on from where the sum was, and say nothing this time
                self.offset = self.offset.wrapping_add(last - now);
                return None;
            }
            self.offset = self.offset.wrapping_add(self.range);
        }
        Some(self.offset.wrapping_add(now))
    }
}

/// A zone or subzone as found.
struct Found {
    name: String,
    counter: Counter,
}

/// The zone in this directory, if its name and counter can be read.
fn found(directory: &Path) -> Option<Found> {
    let text = |file: &str| read_once(&directory.join(file)).ok();
    let name = text("name")?.trim().to_owned();
    if name.is_empty() {
        return None;
    }
    let number = |file: &str| text(file)?.trim().parse::<u64>().ok();
    let energy = directory.join("energy_uj");
    let (Some(range), Some(_)) = (number("max_energy_range_uj"), number("energy_uj")) else {
        tracing::info!(
            "cannot read the energy of the zone '{name}' in {}",
            directory.display()
        );
        return None;
    };
    Some(Found {
        name,
        counter: Counter {
            file: Attribute::new(energy),
            range,
            last: None,
            offset: 0,
        },
    })
}

/// The directories in `directory` whose names start with `prefix`, without links, in the order of their names.
fn directories(directory: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(prefix))
        })
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

struct Zone {
    energy: Counter,
    chart: Charts<Option<u64>>,
    subzones: Vec<Found>,
    subzones_chart: DynChart,
}

struct Powercap {
    zones: Vec<Zone>,
}

fn zones(root: &Path, table: &nd_plugin::Table<Option<u64>>, subtable: &DynTable) -> Vec<Zone> {
    let mut zones = Vec::new();
    // names are the ids of the charts, so a second zone of one name cannot be shown
    let mut names = Vec::new();
    for control_type in directories(root, "intel-rapl") {
        for directory in directories(&control_type, "intel-rapl:") {
            let Some(Found { name, counter }) = found(&directory) else {
                continue;
            };
            if names.contains(&name) {
                continue;
            }
            names.push(name.clone());
            tracing::info!("found the RAPL zone '{name}'");
            let instance = Instance::new(name.clone()).label("zone", name);
            zones.push(Zone {
                energy: counter,
                chart: table.charts(instance.clone()),
                subzones: directories(&directory, "intel-rapl:")
                    .iter()
                    .filter_map(|directory| found(directory))
                    .collect(),
                subzones_chart: subtable.chart(instance),
            });
        }
    }
    zones
}

fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let zones = zones(
        &env.host_path(DIRECTORY),
        &env.table(&ZONE),
        &env.dynamic(&SUBZONES),
    );
    if zones.is_empty() {
        return Err(Failure::disable("there are no powercap zones"));
    }
    Ok(Box::new(Powercap { zones }))
}

impl Module for Powercap {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        for zone in &mut self.zones {
            let energy = zone.energy.read(cx);
            zone.chart.update(cx, &energy);
            let subzones = zone.subzones.iter_mut().map(|subzone| {
                let value = Value::or_gap(subzone.counter.read(cx));
                dyn_dim(&subzone.name)
                    .scale(1, 1_000_000)
                    .incremental(value)
            });
            zone.subzones_chart.update(cx, subzones);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
