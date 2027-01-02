// SPDX-License-Identifier: GPL-3.0-or-later
use nd_plugin::{PluginSink, Rig};
use nd_plugin_test::TestDaemon;
use nd_test::write_files;

use super::*;

const PACKAGE: &str = "intel-rapl/intel-rapl:0";

/// Writes a file of a zone, which has one line.
fn write(host: &Path, zone: &str, file: &str, line: &str) {
    let directory = host.join(DIRECTORY.trim_start_matches('/')).join(zone);
    write_files(&directory, &[(file, &format!("{line}\n"))]);
}

fn zone(host: &Path, path: &str, name: &str, energy: u64) {
    write(host, path, "name", name);
    write(host, path, "max_energy_range_uj", "1000");
    write(host, path, "energy_uj", &energy.to_string());
}

#[test]
fn zones_subzones_and_the_end_of_a_counter() {
    let dir = tempfile::tempdir().unwrap();
    let host = dir.path();
    zone(host, PACKAGE, "package-0", 900);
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

    zone(host, PACKAGE, "package-0", 40);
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
    zone(dir.path(), PACKAGE, "package-0", 900);
    let mut rig = Rig::start(&MODULE, dir.path(), []).unwrap();
    rig.collect().unwrap();
    write(dir.path(), PACKAGE, "energy_uj", "");
    rig.after(1).unwrap();
    write(dir.path(), PACKAGE, "energy_uj", "950");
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
    zone(dir.path(), PACKAGE, "package-0", 200_000_000_000);
    write(dir.path(), PACKAGE, "max_energy_range_uj", "262143328850");
    let mut rig = Rig::start(&MODULE, dir.path(), []).unwrap();
    rig.collect().unwrap();
    let power = |rig: &Rig<Shared>| {
        let chart = rig
            .recorder
            .chart("cpu.powercap_intel_rapl_zone_package-0")
            .unwrap();
        (chart.value("power"), chart.updates)
    };
    write(dir.path(), PACKAGE, "energy_uj", "5");
    rig.after(1).unwrap();
    assert_eq!(power(&rig), (Some(200_000_000_000), 1));
    write(dir.path(), PACKAGE, "energy_uj", "20000005");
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
    zone(dir.path(), PACKAGE, "package-0", 900);
    zone(
        dir.path(),
        "intel-rapl/intel-rapl:0/intel-rapl:0:0",
        "core",
        10,
    );
    let daemon = TestDaemon::new();
    let mut rig = Rig::start(&MODULE, dir.path(), [])
        .unwrap()
        .with_sink(PluginSink::to(daemon.clone()));
    rig.collect().unwrap();
    rig.after(1).unwrap();
    assert_eq!(daemon.charts().len(), 2, "{:?}", daemon.charts());
}
