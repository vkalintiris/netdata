// SPDX-License-Identifier: GPL-3.0-or-later
//! The fixtures were written by the C daemon (revision 6b3acfe8ab) collecting an external plugin's chart once a
//! second: `plain` = i, `negative` = -(37i mod 4096), `fraction` = (7919i mod 100003) / 1000,
//! `huge` = (104729i mod 999983) * 1e6, `gappy` = i except every 7th, `zero`, `constant` = 12345, and a counter.
//! `gorilla-tier0` and `tier1` are one session of the default settings, restarted once so that the daemon
//! wrote their journal v2; `raw-tier0` is a session with `dbengine page type = raw`.

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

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

// ---- the engine

use std::sync::Arc;

use nd_base::{Microseconds, Seconds, SnFlags, StoragePoint};
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_storage::{Collector, Priority, Sample, Tier};

/// An engine for tests: no direct I/O and no wish to see the memory of the machine.
pub fn config(dir: impl Into<PathBuf>, tiers: &[TierConfig]) -> EngineConfig {
    EngineConfig {
        direct_io: false,
        reader_threads: 2,
        available_memory: || None,
        ..EngineConfig::new(dir, tiers.to_vec())
    }
}

pub fn open(config: EngineConfig) -> (Engine, Arc<dyn Tier>) {
    let engine = Engine::open(config).unwrap();
    let tier = engine.tier(0).unwrap();
    (engine, tier)
}

pub fn quota(max_disk_bytes: u64) -> TierConfig {
    TierConfig {
        max_disk_bytes,
        max_retention: None,
    }
}

pub fn id(n: u128) -> uuid::Uuid {
    // spread like real ones
    uuid::Uuid::from_u128(n.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
}

pub fn now() -> Seconds {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_secs() as Seconds
}

pub fn gauge(time: Seconds, value: f64) -> Sample {
    Sample {
        end_time: time as Microseconds * 1_000_000,
        sum: value,
        min: value,
        max: value,
        count: 1,
        anomaly_count: 0,
        flags: SnFlags::NOT_ANOMALOUS,
    }
}

pub fn rate(time: Seconds, value: f64) -> Sample {
    Sample {
        flags: SnFlags::NOT_ANOMALOUS.with(SnFlags::COUNTER_SOURCE),
        ..gauge(time, value)
    }
}

pub fn collect(tier: &Arc<dyn Tier>, metric: u128, update_every: u32) -> Box<dyn Collector> {
    let group = tier.group(metric as u64 / 10);
    tier.metric_or_create(&id(metric), update_every, 0)
        .collect(update_every, &group)
}

/// All points of a range.
pub fn points(
    tier: &Arc<dyn Tier>,
    metric: u128,
    after: Seconds,
    before: Seconds,
) -> Vec<StoragePoint> {
    let Some(metric) = tier.metric(&id(metric)) else {
        return Vec::new();
    };
    let mut cursor = metric.query(after, before, Priority::Normal);
    let mut points = Vec::new();
    let mut batch = [StoragePoint::GAP; 100];
    loop {
        let count = cursor.next_batch(&mut batch);
        if count == 0 {
            return points;
        }
        points.extend_from_slice(&batch[..count]);
    }
}

/// The times and values; NAN is `None`. The number format of tier 0 is not exact, so they are rounded.
pub fn values(
    tier: &Arc<dyn Tier>,
    metric: u128,
    after: Seconds,
    before: Seconds,
) -> Vec<(Seconds, Option<f64>)> {
    points(tier, metric, after, before)
        .iter()
        .map(|p| {
            let value = Some(p.sum).filter(|sum| !sum.is_nan());
            (p.end_time, value.map(|sum| (sum * 1e6).round() / 1e6))
        })
        .collect()
}

/// Compares long lists, and shows only where they differ.
#[track_caller]
pub fn same<T: PartialEq + std::fmt::Debug>(actual: &[T], expected: &[T], what: &str) {
    let common = actual
        .iter()
        .zip(expected)
        .take_while(|(a, b)| a == b)
        .count();
    let near = |list: &[T]| {
        format!(
            "{:?}",
            &list[common.min(list.len())..(common + 2).min(list.len())]
        )
    };
    assert!(
        actual.len() == common && expected.len() == common,
        "{what}: {} of {} are right, then {} instead of {}",
        common,
        expected.len(),
        near(actual),
        near(expected),
    );
}

/// Runs the test `name` where permissions stop it. Root may ignore them: it runs the test again in a second process
/// that lost this right, on Linux. True where the case is to be run.
pub fn without_rights(name: &str) -> bool {
    let temp = tempfile::tempdir().unwrap();
    let locked = temp.path().join("locked");
    std::fs::write(&locked, "").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&locked).is_err() {
        return true;
    }
    #[cfg(target_os = "linux")]
    run_again(name);
    #[cfg(not(target_os = "linux"))]
    eprintln!("{name}: not run, root cannot give up this right here");
    false
}

/// A second process with the test `name`, without the right to ignore permissions.
#[cfg(target_os = "linux")]
fn run_again(name: &str) {
    use std::os::unix::process::CommandExt;

    /// Set for the second process.
    const AGAIN: &str = "ND_TEST_WITHOUT_RIGHTS";
    const CAP_DAC_OVERRIDE: libc::c_ulong = 1;
    const CAP_DAC_READ_SEARCH: libc::c_ulong = 2;

    assert!(
        std::env::var_os(AGAIN).is_none(),
        "{name}: the right to ignore permissions is still there"
    );
    let mut again = std::process::Command::new(std::env::current_exe().unwrap());
    again.args(["--exact", name, "--nocapture"]).env(AGAIN, "1");
    // SAFETY: between fork and exec it only makes system calls. What root gets at the exec is limited by this set.
    unsafe {
        again.pre_exec(|| {
            for right in [CAP_DAC_OVERRIDE, CAP_DAC_READ_SEARCH] {
                if libc::prctl(libc::PR_CAPBSET_DROP, right, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let output = again.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    // a name that is not that of the test would run none, and pass
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{name} without the rights of root: {text}{errors}"
    );
}
