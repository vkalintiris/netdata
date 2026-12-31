// SPDX-License-Identifier: GPL-3.0-or-later
//! Builds the fixture trees and describes what a scan of them finds.

// Each test binary uses its own part of this.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use hwmon::{Chip, Config, ConfigDirs, ReadError, Role, Warning};
use tempfile::TempDir;

const ROLES: [(Role, &str); 16] = [
    (Role::Input, "input"),
    (Role::Average, "average"),
    (Role::Min, "min"),
    (Role::Max, "max"),
    (Role::CriticalMin, "lcrit"),
    (Role::CriticalMax, "crit"),
    (Role::Cap, "cap"),
    (Role::Emergency, "emergency"),
    (Role::Fault, "fault"),
    (Role::Alarm, "alarm"),
    (Role::MinAlarm, "min_alarm"),
    (Role::MaxAlarm, "max_alarm"),
    (Role::CriticalMinAlarm, "lcrit_alarm"),
    (Role::CriticalMaxAlarm, "crit_alarm"),
    (Role::CapAlarm, "cap_alarm"),
    (Role::EmergencyAlarm, "emergency_alarm"),
];

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}

/// A tree of sysfs from the description in `tests/fixtures`.
pub fn sysfs(fixture: &str) -> TempDir {
    let root = TempDir::new().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(fixture);
    let mut dir = PathBuf::new();
    for line in fs::read_to_string(source).unwrap().lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[') {
            dir = root.path().join(name.trim_end_matches(']'));
            fs::create_dir_all(&dir).unwrap();
        } else if let Some(link) = line.strip_prefix("link ") {
            let (path, target) = link.split_once(' ').unwrap();
            let path = root.path().join(path);
            fs::create_dir_all(parent(&path)).unwrap();
            symlink(target, path).unwrap();
        } else {
            let (name, content) = line.split_once(' ').unwrap_or((line, ""));
            write(&dir.join(name), content);
        }
    }
    root
}

pub fn write(path: &Path, line: &str) {
    fs::create_dir_all(parent(path)).unwrap();
    fs::write(path, format!("{line}\n")).unwrap();
}

/// A system with these configuration files, paths relative to the directory: `etc/...` are the
/// system's, `user/...` and `stock/...` netdata's.
pub fn configure(files: &[(&str, &str)]) -> (Config, Vec<Warning>, TempDir) {
    let root = TempDir::new().unwrap();
    for dir in ["etc", "user", "stock"] {
        fs::create_dir(root.path().join(dir)).unwrap();
    }
    for (path, text) in files {
        write(&root.path().join(path), text);
    }
    let (config, warnings) = Config::load(&ConfigDirs {
        system: root.path().join("etc"),
        netdata_user: root.path().join("user"),
        netdata_stock: root.path().join("stock"),
    });
    (config, warnings, root)
}

/// The chips of a fixture with this `sensors3.conf`; the tree lives as long as the first value.
pub fn scan(fixture: &str, conf: &str) -> (TempDir, Vec<Chip>) {
    let root = sysfs(fixture);
    let (config, warnings, _files) = configure(&[("etc/sensors3.conf", conf)]);
    assert!(warnings.is_empty(), "{warnings:?}");
    let chips = hwmon::scan(root.path(), &config).unwrap();
    (root, chips)
}

pub fn value(result: Result<f64, ReadError>) -> String {
    match result {
        Ok(value) => format!("{}", (value * 1e6).round() / 1e6),
        Err(error) => format!("({error})"),
    }
}

/// One line for each chip, followed by one for each of its sensors.
pub fn describe(chips: &[Chip]) -> String {
    let mut text = String::new();
    for chip in chips {
        let name = |part: &Option<String>| part.clone().unwrap_or_else(|| "-".to_owned());
        let path = chip.path.file_name().unwrap().to_string_lossy();
        text += &format!(
            "{} [{path} {} {}]\n",
            chip.id,
            name(&chip.device),
            name(&chip.subsystem)
        );
        for sensor in &chip.sensors {
            text += &format!("  {} {}", sensor.kind.name(), sensor.feature);
            if let Some(label) = &sensor.label {
                text += &format!(" '{label}'");
            }
            text += ":";
            for (role, role_name) in ROLES {
                if let Some(result) = sensor.read(role) {
                    text += &format!(" {role_name}={}", value(result));
                }
            }
            text += "\n";
        }
    }
    text
}
