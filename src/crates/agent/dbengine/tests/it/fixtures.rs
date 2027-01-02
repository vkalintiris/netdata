// SPDX-License-Identifier: GPL-3.0-or-later
//! The fixtures were written by the C daemon (revision 6b3acfe8ab) collecting an external plugin's chart once a
//! second: `plain` = i, `negative` = -(37i mod 4096), `fraction` = (7919i mod 100003) / 1000,
//! `huge` = (104729i mod 999983) * 1e6, `gappy` = i except every 7th, `zero`, `constant` = 12345, and a counter.
//! `gorilla-tier0` and `tier1` are one session of the default settings, restarted once so that the daemon
//! wrote their journal v2; `raw-tier0` is a session with `dbengine page type = raw`.

use std::fs;
use std::path::{Path, PathBuf};

use nd_dbengine::Uuid;
use nd_dbengine::format::journal_v1::{self, Replayed, Transaction};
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

/// The directory of a fixture. Cargo says where this crate is; who starts a test program on another machine has to.
pub fn fixture_dir(name: &str) -> PathBuf {
    let here = std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or(env!("CARGO_MANIFEST_DIR").into());
    Path::new(&here).join("tests/fixtures").join(name)
}

pub fn fixture(name: &str, kind: FileKind) -> Vec<u8> {
    fs::read(fixture_dir(name).join(kind.file_name(1))).unwrap()
}

/// Copies the pair of a fixture, and its journal v2 if there is one.
pub fn copy_fixture(name: &str, to: &Path) {
    for kind in [DATA, V1, V2] {
        let from = fixture_dir(name).join(kind.file_name(1));
        if from.exists() {
            fs::copy(from, to.join(kind.file_name(1))).unwrap();
        }
    }
}

/// A tier directory holding copies of fixture pairs: `(file number, fixture, with journal v2)`.
pub fn tier(files: &[(u32, &str, bool)]) -> (tempfile::TempDir, TierDir) {
    let temp = tempfile::tempdir().unwrap();
    let dir = TierDir::new(temp.path(), false);
    for &(fileno, name, indexed) in files {
        for kind in [DATA, V1, V2] {
            if kind != V2 || indexed {
                fs::write(dir.file(kind, fileno), fixture(name, kind)).unwrap();
            }
        }
    }
    (temp, dir)
}

/// The transactions of a journal v1, and what else its replay found.
pub fn replay(journal: &[u8]) -> (Vec<Transaction>, Replayed) {
    let mut transactions = Vec::new();
    let replayed = journal_v1::replay(
        journal.len() as u64,
        |position, buffer| {
            let rest = &journal[position as usize..];
            let read = rest.len().min(buffer.len());
            buffer[..read].copy_from_slice(&rest[..read]);
            Ok(read)
        },
        |transaction| transactions.push(transaction),
    );
    (transactions, replayed)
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
    run_with(dir, options(tier))
}

pub fn run_with(dir: &TierDir, options: Options) -> (Recovered, MetricTable) {
    let mut table = MetricTable::default();
    let state = recover(dir, options, &mut table).unwrap();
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

pub const DATA: FileKind = FileKind::Datafile;
pub const V1: FileKind = FileKind::Journal;
pub const V2: FileKind = FileKind::JournalV2;

/// The index that C wrote.
pub fn c_index() -> Vec<u8> {
    fixture("gorilla-tier0", V2)
}

/// Two fixture pairs: an older indexed one and the newest one.
pub fn two() -> (tempfile::TempDir, TierDir) {
    tier(&[(1, "gorilla-tier0", true), (2, "raw-tier0", false)])
}

pub fn edit(dir: &TierDir, kind: FileKind, fileno: u32, change: impl FnOnce(&mut Vec<u8>)) {
    let path = dir.file(kind, fileno);
    let mut bytes = fs::read(&path).unwrap();
    change(&mut bytes);
    fs::write(path, bytes).unwrap();
}

pub fn aside(dir: &TierDir) -> Vec<String> {
    let mut found = names(dir);
    found.retain(|n| n.contains(".invalid"));
    found
}

pub fn files(dir: &TierDir, fileno: u32) -> [bool; 3] {
    [DATA, V1, V2].map(|kind| dir.file(kind, fileno).exists())
}
