// SPDX-License-Identifier: GPL-3.0-or-later
//! The fixtures were written by the C daemon (revision 6b3acfe8ab) collecting an external plugin's chart once a
//! second: `plain` = i, `negative` = -(37i mod 4096), `fraction` = (7919i mod 100003) / 1000,
//! `huge` = (104729i mod 999983) * 1e6, `gappy` = i except every 7th, `zero`, `constant` = 12345, and a counter.
//! `gorilla-tier0` and `tier1` are one session of the default settings, restarted once so that the daemon
//! wrote their journal v2; `raw-tier0` is a session with `dbengine page type = raw`.

#![allow(dead_code)]

use std::fs;
use std::path::Path;

use nd_dbengine::Uuid;
use nd_dbengine::format::recovery::{Options, Recovered};
use nd_dbengine::format::{FileKind, MetricTable, TierDir, recover};

pub const NOW: i64 = 1_798_600_000;
/// The time of the first sample of `gorilla-tier0`, which is i = 2.
pub const FIRST: i64 = 1_798_566_787;

pub fn uuid(hex: &str) -> Uuid {
    std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
}

pub fn plain() -> Uuid {
    uuid("0310777e215144c1ac2a7318610032db")
}

pub fn fixture(name: &str, kind: FileKind) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .join(kind.file_name(1));
    fs::read(path).unwrap()
}

/// A tier directory holding copies of fixture pairs: `(file number, fixture, with journal v2)`.
pub fn tier(files: &[(u32, &str, bool)]) -> (tempfile::TempDir, TierDir) {
    let temp = tempfile::tempdir().unwrap();
    let dir = TierDir::new(temp.path(), false);
    for &(fileno, name, indexed) in files {
        for kind in [FileKind::Datafile, FileKind::Journal, FileKind::JournalV2] {
            if kind == FileKind::JournalV2 && !indexed {
                continue;
            }
            fs::write(dir.file(kind, fileno), fixture(name, kind)).unwrap();
        }
    }
    (temp, dir)
}

pub fn options(tier: usize) -> Options {
    Options {
        tier,
        target_datafile_size: 1 << 20,
        journal_integrity_check: false,
        now_s: NOW,
    }
}

pub fn run(dir: &TierDir, tier: usize) -> (Recovered, MetricTable) {
    let mut table = MetricTable::default();
    let state = recover(dir, options(tier), &mut table).unwrap();
    (state, table)
}

pub fn names(dir: &TierDir) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}
