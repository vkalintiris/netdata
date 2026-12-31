// SPDX-License-Identifier: GPL-3.0-or-later
//! Which chip is read, and by which name.

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use common::{configure, write};
use hwmon::{Chip, Config, Role};

fn file(root: &Path, path: &str, line: &str) {
    write(&root.join(path), line);
}

fn link(root: &Path, path: &str, target: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    symlink(target, path).unwrap();
}

fn only(root: &Path, config: &Config) -> Chip {
    let mut chips = hwmon::scan(root, config).unwrap();
    assert_eq!(chips.len(), 1);
    chips.remove(0)
}

fn input(chip: &Chip) -> Option<f64> {
    chip.sensors[0].read(Role::Input).unwrap().ok()
}

#[test]
fn a_number_that_another_chip_got_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // a chip of a device, whose own directory ends in hwmonN, and a virtual one
    for (class, device) in [
        ("hwmon7", "devices/platform/a.0/hwmon/hwmon7"),
        ("hwmon8", "devices/virtual/hwmon/hwmon8"),
    ] {
        file(root, &format!("{device}/name"), "first");
        file(root, &format!("{device}/temp1_input"), "1000");
        link(
            root,
            &format!("class/hwmon/{class}"),
            &format!("../../{device}"),
        );
    }
    link(
        root,
        "devices/platform/a.0/hwmon/hwmon7/device",
        "../../../a.0",
    );
    let chips = hwmon::scan(root, &Config::default()).unwrap();
    assert_eq!(chips.iter().map(input).collect::<Vec<_>>(), [Some(1.0); 2]);
    assert_eq!(chips[0].path, root.join("class/hwmon/hwmon7"));
    assert!(
        chips[0]
            .device_path
            .as_ref()
            .unwrap()
            .ends_with("devices/platform/a.0")
    );
    assert_eq!(chips[1].device_path, None);

    // both leave, and others come with their numbers, one even at the same place
    fs::remove_dir_all(root.join("devices/platform/a.0")).unwrap();
    fs::remove_file(root.join("class/hwmon/hwmon7")).unwrap();
    file(
        root,
        "devices/platform/b.0/hwmon/hwmon7/temp1_input",
        "2000",
    );
    link(
        root,
        "class/hwmon/hwmon7",
        "../../devices/platform/b.0/hwmon/hwmon7",
    );
    fs::remove_dir_all(root.join("devices/virtual/hwmon/hwmon8")).unwrap();
    file(root, "devices/virtual/hwmon/hwmon8/temp1_input", "3000");
    assert_eq!(chips.iter().map(input).collect::<Vec<_>>(), [None; 2]);
}

#[test]
fn an_ignored_attribute_is_not_offered() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (name, value) in [
        ("name", "x"),
        ("temp1_input", "1000"),
        ("temp1_min", "5000"),
        ("temp1_max", "9000"),
    ] {
        file(root, &format!("class/hwmon/hwmon0/{name}"), value);
    }
    let (config, warnings, _files) =
        configure(&[("etc/sensors3.conf", "chip \"x-*\"\nignore temp1_min")]);
    assert!(warnings.is_empty());
    let chip = only(root, &config);
    let sensor = &chip.sensors[0];
    assert!(!sensor.has(Role::Min));
    assert!(sensor.has(Role::Max) && sensor.has(Role::Input));
}

#[test]
fn an_sdio_chip_is_named_as_one() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let function = "devices/soc/mmc_host/mmc1/mmc1:0001/mmc1:0001:1";
    // the number that the card gives its function, in a plain file
    file(root, &format!("{function}/device"), "0x4345");
    link(
        root,
        &format!("{function}/subsystem"),
        "../../../../../../bus/sdio",
    );
    let class = format!("{function}/hwmon/hwmon0");
    file(root, &format!("{class}/name"), "wifi");
    file(root, &format!("{class}/temp1_input"), "1000");
    link(root, &format!("{class}/device"), "../../../mmc1:0001:1");
    link(root, "class/hwmon/hwmon0", &format!("../../{class}"));

    assert_eq!(only(root, &Config::default()).id, "wifi-sdio-1:0001:1");
    for pattern in ["wifi-sdio-*", "*-sdio-1:0001:1"] {
        let (config, warnings, _files) = configure(&[(
            "etc/sensors3.conf",
            &format!("chip \"{pattern}\"\nlabel temp1 Radio"),
        )]);
        assert!(warnings.is_empty(), "{pattern}");
        assert_eq!(
            only(root, &config).sensors[0].label.as_deref(),
            Some("Radio"),
            "{pattern}"
        );
    }
}
