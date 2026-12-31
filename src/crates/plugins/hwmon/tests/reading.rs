// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading again and again, and the ways in which there is no value.

mod common;

use std::fs;

use common::{configure, sysfs, value, write};
use hwmon::{Chip, ReadError, Role};
use tempfile::TempDir;

fn coretemp(conf: &str) -> (TempDir, Vec<Chip>) {
    let tree = sysfs("coretemp.tree");
    let (config, warnings, _files) = configure(&[("etc/sensors3.conf", conf)]);
    assert!(warnings.is_empty(), "{warnings:?}");
    let chips = hwmon::scan(tree.path(), &config).unwrap();
    (tree, chips)
}

#[test]
fn every_read_is_new() {
    let (tree, chips) = coretemp("");
    let sensor = &chips[0].sensors[0];
    let file = tree.path().join("class/hwmon/hwmon2/temp1_input");
    let read = |content: &str| {
        write(&file, content);
        sensor.read(Role::Input).unwrap()
    };

    assert_eq!(value(read("50000")), "50");
    assert!(matches!(read("-5000"), Ok(v) if v == -5.0));
    for garbage in ["", "N/A", "nan", "inf"] {
        assert!(
            matches!(read(garbage), Err(ReadError::NotANumber(_))),
            "{garbage}"
        );
    }

    fs::remove_file(&file).unwrap();
    assert!(matches!(
        sensor.read(Role::Input),
        Some(Err(ReadError::Io { .. }))
    ));

    assert!(sensor.has(Role::Max));
    assert!(!sensor.has(Role::Min));
    assert!(sensor.read(Role::Min).is_none());
}

#[test]
fn a_write_only_attribute_cannot_be_read() {
    let tree = sysfs("coretemp.tree");
    let file = tree.path().join("class/hwmon/hwmon2/temp1_input");
    fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o200)).unwrap();
    let chips = hwmon::scan(tree.path(), &Default::default()).unwrap();

    // The sensor is still there.
    let sensor = &chips[0].sensors[0];
    assert_eq!(sensor.feature, "temp1");
    assert!(!sensor.has(Role::Input));
}

/// Whether the error is the one that an expression should give.
type Expected = fn(&ReadError) -> bool;

#[test]
fn computes_that_cannot_be_applied() {
    let cases: [(&str, Expected); 5] = [
        ("@+temp9_input", |e| matches!(e, ReadError::UnknownName(_))),
        ("temp1_input", |e| matches!(e, ReadError::Circle)),
        ("temp2_input", |e| matches!(e, ReadError::Circle)),
        ("`(0-@)", |e| matches!(e, ReadError::Undefined)),
        ("^(@*@)", |e| matches!(e, ReadError::Infinite)),
    ];
    for (expr, expected) in cases {
        let conf =
            format!("chip \"coretemp-*\"\ncompute temp1 {expr}, @\ncompute temp2 temp1_input, @");
        let (_tree, chips) = coretemp(&conf);
        let result = chips[0].sensors[0].read(Role::Input).unwrap();
        assert!(result.as_ref().is_err_and(expected), "{expr}: {result:?}");
    }
}

#[test]
fn a_system_without_sensors_has_no_chips() {
    let empty = TempDir::new().unwrap();
    assert!(
        hwmon::scan(empty.path(), &Default::default())
            .unwrap()
            .is_empty()
    );
}
