// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tests of the logger share.

// each test binary uses its own part
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use nd_log::{Logger, Settings, invocation_id};

/// How a line shows an error of the system: its key, and number 1 with its text.
#[cfg(unix)]
pub const ERROR: (&str, &str) = ("errno", "1, Operation not permitted");
#[cfg(windows)]
pub const ERROR: (&str, &str) = ("winerror", "1, Incorrect function.");

pub const INVOCATION: &str = "0123456789abcdef0123456789abcdef";

pub fn logger() -> Logger {
    Logger::new("netdata", invocation_id(Some(INVOCATION), None))
}

/// Every source to `<dir>/<source>.log`, with `options` before the '@'.
pub fn settings(dir: &Path, options: &str) -> Settings {
    let dir = dir.display().to_string();
    let mut s = Settings::defaults(&dir, false, None);
    for (setting, name) in [
        (&mut s.daemon, "daemon"),
        (&mut s.collector, "collector"),
        (&mut s.access, "access"),
        (&mut s.health, "health"),
        (&mut s.aclk, "aclk"),
    ] {
        *setting = format!("{options}@{dir}/{name}.log");
    }
    // the level of the section would hide the debug lines of these three
    s.level = "info".to_owned();
    s
}

/// The lines of a log file, without what changes from run to run.
pub fn lines(path: PathBuf) -> Vec<String> {
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    text.lines().map(without_volatile).collect()
}

/// The objects of a JSON log file, without what changes from run to run. Compared as values: the order of keys in
/// `serde_json` depends on the features that other crates turn on.
pub fn objects(path: PathBuf) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    text.lines()
        .map(|line| {
            let mut object: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(line).unwrap();
            for key in ["time", "tid", "thread"] {
                object.remove(key);
            }
            object.into()
        })
        .collect()
}

/// Drops `time`, `tid` and `thread` from a logfmt line.
pub fn without_volatile(line: &str) -> String {
    let mut line = line.to_owned();
    for key in ["time=", "tid=", "thread="] {
        if let Some(start) = line.find(key) {
            let end = line[start..]
                .find(' ')
                .map_or(line.len(), |n| start + n + 1);
            line.replace_range(start..end, "");
        }
    }
    line.trim_end().to_owned()
}
