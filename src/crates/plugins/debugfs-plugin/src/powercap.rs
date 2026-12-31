// SPDX-License-Identifier: GPL-3.0-or-later
//! The power that the RAPL zones of Intel processors use, from their energy counters.
//!
//! `/sys/devices/virtual/powercap/intel-rapl/intel-rapl:0` is a zone (a package), `intel-rapl:0:0` below it a subzone (cores,
//! memory...). Each zone has a chart of its own power and one with the power of its subzones. The zones are found once.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nd_plugin::{
    Algorithm, Attribute, ChartDef, Charts, Cx, DimensionSpec, DynChart, DynDim, DynTable, Env,
    Failure, Instance, Module, ModuleDef, Start, Value, dim, read_once,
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
                DynDim {
                    spec: DimensionSpec {
                        id: &subzone.name,
                        name: "",
                        algorithm: Algorithm::Incremental,
                        multiplier: 1,
                        divisor: 1_000_000,
                        hidden: false,
                    },
                    value,
                }
            });
            zone.subzones_chart.update(cx, subzones);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use nd_plugin::Rig;

    use super::*;

    fn zone(host: &Path, path: &str, name: &str, energy: u64) {
        let directory = host.join(DIRECTORY.trim_start_matches('/')).join(path);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("name"), format!("{name}\n")).unwrap();
        std::fs::write(directory.join("max_energy_range_uj"), "1000\n").unwrap();
        std::fs::write(directory.join("energy_uj"), format!("{energy}\n")).unwrap();
    }

    #[test]
    fn zones_subzones_and_the_end_of_a_counter() {
        let dir = tempfile::tempdir().unwrap();
        let host = dir.path();
        zone(host, "intel-rapl/intel-rapl:0", "package-0", 900);
        zone(host, "intel-rapl/intel-rapl:0/intel-rapl:0:0", "core", 10);
        zone(host, "intel-rapl/intel-rapl:0/intel-rapl:0:1", "dram", 20);
        zone(host, "intel-rapl/intel-rapl:1", "psys", 5);
        // not a zone for this plugin, as it is not for C
        zone(host, "intel-rapl-mmio/intel-rapl-mmio:0", "package-0", 1);

        let mut rig = Rig::start(&MODULE, host, []).unwrap();
        rig.collect().unwrap();
        assert_eq!(
            rig.recorder.live(),
            [
                "cpu.powercap_intel_rapl_subzones_package-0",
                "cpu.powercap_intel_rapl_zone_package-0",
                "cpu.powercap_intel_rapl_zone_psys",
            ]
        );
        let chart = rig
            .recorder
            .chart("cpu.powercap_intel_rapl_zone_package-0")
            .unwrap();
        assert_eq!(chart.context, "cpu.powercap_intel_rapl_zone");
        assert_eq!(
            (chart.priority, chart.module.as_str()),
            (1007, "intel_rapl")
        );
        assert_eq!(chart.label("zone"), Some("package-0"));
        assert_eq!(chart.value("power"), Some(900));
        let subzones = rig
            .recorder
            .chart("cpu.powercap_intel_rapl_subzones_package-0")
            .unwrap();
        assert_eq!(
            (subzones.value("core"), subzones.value("dram")),
            (Some(10), Some(20))
        );

        zone(host, "intel-rapl/intel-rapl:0", "package-0", 40);
        rig.after(1).unwrap();
        let chart = rig
            .recorder
            .chart("cpu.powercap_intel_rapl_zone_package-0")
            .unwrap();
        assert_eq!(chart.value("power"), Some(1040));
    }

    #[test]
    fn a_counter_that_holds_no_number_gives_a_gap() {
        let dir = tempfile::tempdir().unwrap();
        zone(dir.path(), "intel-rapl/intel-rapl:0", "package-0", 900);
        let mut rig = Rig::start(&MODULE, dir.path(), []).unwrap();
        rig.collect().unwrap();
        let directory = dir
            .path()
            .join("sys/devices/virtual/powercap/intel-rapl/intel-rapl:0");
        std::fs::write(directory.join("energy_uj"), "\n").unwrap();
        rig.after(1).unwrap();
        std::fs::write(directory.join("energy_uj"), "950\n").unwrap();
        rig.after(1).unwrap();
        let chart = rig
            .recorder
            .chart("cpu.powercap_intel_rapl_zone_package-0")
            .unwrap();
        assert_eq!((chart.value("power"), chart.updates), (Some(950), 2));
    }

    #[test]
    fn a_reset_is_no_spike() {
        let dir = tempfile::tempdir().unwrap();
        let path = "intel-rapl/intel-rapl:0";
        zone(dir.path(), path, "package-0", 0);
        let directory = dir
            .path()
            .join(DIRECTORY.trim_start_matches('/'))
            .join(path);
        let write = |file: &str, value: u64| {
            std::fs::write(directory.join(file), format!("{value}\n")).unwrap();
        };
        write("max_energy_range_uj", 262_143_328_850);
        write("energy_uj", 200_000_000_000);
        let mut rig = Rig::start(&MODULE, dir.path(), []).unwrap();
        rig.collect().unwrap();
        let power = |rig: &Rig<Shared>| {
            let chart = rig
                .recorder
                .chart("cpu.powercap_intel_rapl_zone_package-0")
                .unwrap();
            (chart.value("power"), chart.updates)
        };
        write("energy_uj", 5);
        rig.after(1).unwrap();
        assert_eq!(power(&rig), (Some(200_000_000_000), 1));
        write("energy_uj", 20_000_005);
        rig.after(1).unwrap();
        assert_eq!(power(&rig), (Some(200_020_000_000), 2));
    }

    #[test]
    fn without_zones_the_module_is_off() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Rig::start(&MODULE, dir.path(), []).is_err());
    }

    /// What the daemon refuses would disable the plugin.
    #[test]
    fn the_daemon_takes_it() {
        let dir = tempfile::tempdir().unwrap();
        zone(dir.path(), "intel-rapl/intel-rapl:0", "package-0", 900);
        zone(
            dir.path(),
            "intel-rapl/intel-rapl:0/intel-rapl:0:0",
            "core",
            10,
        );
        let daemon = nd_plugin_test::TestDaemon::new();
        let mut rig = Rig::start(&MODULE, dir.path(), []).unwrap();
        rig.sink = nd_plugin::PluginSink::to(daemon.clone());
        rig.collect().unwrap();
        rig.after(1).unwrap();
        assert_eq!(daemon.charts().len(), 2, "{:?}", daemon.charts());
    }
}
