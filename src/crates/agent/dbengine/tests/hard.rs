// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine under load, killed at any moment, and with a disk that fails.

mod common;

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::thread;
use std::time::Duration;

use common::*;
use nd_base::Seconds;
use nd_dbengine::EngineConfig;
use nd_storage::Tier;

/// What metric `n` has at `time`. All values fit the number format, so they are exact.
fn sample(n: u128, time: Seconds) -> f64 {
    ((time as u64).wrapping_mul(7919 + n as u64) % 99_991) as f64
}

/// Reads a range and checks every point. The points must have no hole. Returns their number.
fn check(tier: &Arc<dyn Tier>, n: u128, after: Seconds, before: Seconds, what: &str) -> usize {
    let values = values(tier, n, after, before);
    if let Some(&(first, _)) = values.first() {
        let expected: Vec<_> = (0..values.len() as i64)
            .map(|i| (first + i, Some(sample(n, first + i))))
            .collect();
        same(&values, &expected, what);
    }
    values.len()
}

#[test]
fn collection_queries_flushing_and_rotation_at_the_same_time() {
    queries_while_files_are_written_and_deleted(8 << 20);
}

/// The same with a cache that holds next to nothing: queries go to the indexes of files that rotation deletes.
#[test]
fn queries_of_files_that_are_deleted_read_their_indexes_from_disk() {
    queries_while_files_are_written_and_deleted(64 << 10);
}

fn queries_while_files_are_written_and_deleted(page_cache_bytes: u64) {
    const COLLECTORS: u128 = 4;
    const METRICS: u128 = 60;
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(EngineConfig {
        page_cache_bytes,
        pages_per_extent: 40,
        ..config(temp.path(), &[quota(3 << 20)])
    });
    let start = now() - 200_000;
    let length = 25_000;
    let progress: Vec<_> = (0..COLLECTORS).map(|_| AtomicI64::new(start - 1)).collect();
    let done = AtomicBool::new(false);
    let largest_cache = AtomicU64::new(0);
    let read = AtomicU64::new(0);
    thread::scope(|scope| {
        let collecting: Vec<_> = progress
            .iter()
            .zip(0u128..)
            .map(|(progress, thread)| {
                let tier = &tier;
                scope.spawn(move || {
                    let mut collectors: Vec<_> = (0..METRICS)
                        .map(|n| (n, collect(tier, thread * 1000 + n, 1)))
                        .collect();
                    for time in start..start + length {
                        for (n, collector) in &mut collectors {
                            collector.store(gauge(time, sample(thread * 1000 + *n, time)));
                        }
                        progress.store(time, Relaxed);
                    }
                })
            })
            .collect();
        for reader in 0..4u64 {
            let (tier, engine) = (&tier, &engine);
            let (progress, done) = (&progress, &done);
            let (largest_cache, read) = (&largest_cache, &read);
            scope.spawn(move || {
                let mut random = 0x9e37_79b9 + reader;
                while !done.load(Relaxed) {
                    random = random
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1);
                    let thread = u128::from(random >> 40) % COLLECTORS;
                    let n = thread * 1000 + u128::from(random >> 33) % METRICS;
                    let collected = progress[thread as usize].load(Relaxed);
                    let back = (random >> 20) as i64 % 12_000;
                    let after = (collected - back).max(start);
                    let count = check(tier, n, after, collected, "while collecting");
                    // a point that was collected is there, unless rotation took it
                    let Some(retention) = tier.retention(&id(n)) else {
                        // of a thread that was done early, rotation can take everything
                        let now = progress[thread as usize].load(Relaxed);
                        assert!(collected < start || now == start + length - 1);
                        continue;
                    };
                    let expected = collected - after.max(retention.first) + 1;
                    assert!(count as i64 >= expected, "{count} of {expected} points");
                    read.fetch_add(count as u64, Relaxed);
                    largest_cache.fetch_max(engine.statistics().cache.bytes, Relaxed);
                }
            });
        }
        for collecting in collecting {
            collecting.join().unwrap();
        }
        done.store(true, Relaxed);
    });
    engine.flush();
    let statistics = engine.statistics();
    assert_eq!(statistics.dirty_bytes, 0);
    assert!(statistics.tiers[0].files_deleted > 5, "{statistics:?}");
    assert_eq!(
        (
            statistics.tiers[0].write_errors,
            statistics.tiers[0].pages_lost
        ),
        (0, 0)
    );
    // that rotation deletes files which queries want to read is no failure
    assert_eq!(
        (
            statistics.tiers[0].open_errors,
            statistics.tiers[0].read_errors
        ),
        (0, 0)
    );
    // The size follows the pages being collected, which are about as much as the configured size here.
    let allowed = page_cache_bytes.max(8 << 20) * 2;
    assert!(largest_cache.load(Relaxed) <= allowed, "{largest_cache:?}");
    assert!(read.load(Relaxed) > 0);
    // a thread that was done early may have nothing left
    let left = (0..COLLECTORS)
        .flat_map(|thread| (0..METRICS).map(move |n| thread * 1000 + n))
        .map(|n| check(&tier, n, 0, i64::MAX, "at the end"));
    assert!(left.sum::<usize>() > 500_000);
}

#[test]
fn a_small_cache_serves_a_large_query() {
    let temp = tempfile::tempdir().unwrap();
    let bytes = 1 << 20;
    let config = || EngineConfig {
        page_cache_bytes: bytes,
        ..config(temp.path(), &[quota(0)])
    };
    let start = now() - 200_000;
    let (engine, tier) = open(config());
    let mut collectors: Vec<_> = (0..200).map(|n| (n, collect(&tier, n, 1))).collect();
    for time in start..start + 20_000 {
        for (n, collector) in &mut collectors {
            collector.store(gauge(time, sample(*n, time)));
        }
    }
    drop(collectors);
    drop((engine, tier));

    let (engine, tier) = open(config());
    thread::scope(|scope| {
        for reader in 0..8 {
            let (engine, tier) = (&engine, &tier);
            scope.spawn(move || {
                for n in (reader..200).step_by(8) {
                    assert_eq!(check(tier, n, 0, i64::MAX, "small cache"), 20_000);
                    let cache = engine.statistics().cache;
                    // a part for the pages, and at least 5 MiB for extents
                    assert!(cache.bytes <= bytes + (5 << 20), "{cache:?}");
                }
            });
        }
    });
    let cache = engine.statistics().cache;
    assert!(cache.evicted > 0 && cache.hits > 0, "{cache:?}");
}

#[test]
fn a_query_over_all_metrics_does_not_read_the_extents_again_and_again() {
    let temp = tempfile::tempdir().unwrap();
    // the pages take four times the memory of the cache
    let config = || EngineConfig {
        page_cache_bytes: 4 << 20,
        available_memory: || Some(4 << 30),
        memory_protection_bytes: 1 << 30,
        ..config(temp.path(), &[quota(0)])
    };
    let start = now() - 200_000;
    let metrics = 2000;
    {
        let (_engine, tier) = open(config());
        let mut collectors: Vec<_> = (0..metrics).map(|n| (n, collect(&tier, n, 1))).collect();
        for time in start..start + 2000 {
            for (n, collector) in &mut collectors {
                collector.store(gauge(time, sample(*n, time)));
            }
        }
    }
    let (engine, tier) = open(config());
    let on_disk = tier.statistics().disk_used;
    // the maintenance has to look at the memory once
    thread::sleep(Duration::from_millis(200));
    for round in 0..2 {
        // in an order that no extent has
        for n in 0..metrics {
            assert_eq!(check(&tier, n * 1009 % metrics, 0, i64::MAX, "all"), 2000);
        }
        let read = engine.statistics().tiers[0].bytes_read;
        assert!(read < on_disk * 7 / 2, "round {round}: {read} of {on_disk}");
    }
}

// ---- a daemon that dies

const DIR: &str = "ND_DBENGINE_TEST_DIR";
const CHILD_METRICS: u128 = 150;

/// The process that is killed: it collects as fast as it can, each metric from where its files end.
#[test]
fn child() {
    let Ok(dir) = std::env::var(DIR) else {
        return;
    };
    let (_engine, tier) = open(config(dir, &[quota(3 << 20)]));
    let start = now() - 5_000_000;
    let mut collectors: Vec<_> = (0..CHILD_METRICS)
        .map(|n| {
            let next = tier.retention(&id(n)).map_or(start, |r| r.last + 1);
            (n, next, collect(&tier, n, 1))
        })
        .collect();
    loop {
        for (n, next, collector) in &mut collectors {
            collector.store(gauge(*next, sample(*n, *next)));
            *next += 1;
        }
    }
}

fn run_child(dir: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "child", "--nocapture"])
        .env(DIR, dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[test]
fn a_daemon_that_is_killed_loses_only_what_was_in_memory() {
    let temp = tempfile::tempdir().unwrap();
    let mut random = u64::from(std::process::id());
    let mut lasts = vec![0; CHILD_METRICS as usize];
    // the newest datafile that had pages of a metric: rotation takes a metric with it
    let mut newest_file = vec![0; CHILD_METRICS as usize];
    for round in 0..25 {
        random = random
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040);
        let mut child = run_child(temp.path()).spawn().unwrap();
        thread::sleep(Duration::from_micros(20_000 + (random >> 33) % 180_000));
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "the child ends only by the kill"
        );
        child.kill().unwrap();
        child.wait().unwrap();

        let (engine, tier) = open(config(temp.path(), &[quota(3 << 20)]));
        engine.flush();
        let journals = journals(temp.path());
        let oldest_file = journals.first().map_or(0, |journal| journal.0);
        for n in 0..CHILD_METRICS {
            let id_bytes = *id(n).as_bytes();
            let holds = |bytes: &[u8]| bytes.windows(16).any(|window| window == id_bytes);
            if let Some((fileno, _)) = journals.iter().rev().find(|(_, bytes)| holds(bytes)) {
                newest_file[n as usize] = *fileno;
            }
            let Some(retention) = tier.retention(&id(n)) else {
                // A metric whose later samples were only in memory in every run since is rotated out like any other.
                let rotated = newest_file[n as usize] < oldest_file;
                assert!(
                    lasts[n as usize] == 0 || rotated,
                    "round {round}: metric {n} is lost"
                );
                lasts[n as usize] = 0;
                continue;
            };
            let what = format!("round {round}, metric {n}");
            // no hole over all runs: each one went on where the one before had stopped
            let count = check(&tier, n, 0, i64::MAX, &what);
            assert_eq!(count as i64, retention.last - retention.first + 1, "{what}");
            assert!(retention.last >= lasts[n as usize], "{what}");
            lasts[n as usize] = retention.last;
        }
        drop((engine, tier));
        for entry in fs::read_dir(temp.path().join("dbengine")).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            // a file whose creation was interrupted has nothing in it
            let empty = entry.metadata().unwrap().len() <= 4096;
            assert!(
                !name.contains("invalid") || empty || name.contains(".njf"),
                "{name}"
            );
            assert!(!name.ends_with(".new"), "{name}");
        }
    }
    assert!(lasts.iter().filter(|&&last| last > 0).count() > 100);
}

/// The journals of tier 0, oldest first. Each names the metrics of its datafile.
fn journals(dir: &Path) -> Vec<(u32, Vec<u8>)> {
    let mut journals: Vec<_> = fs::read_dir(dir.join("dbengine"))
        .unwrap()
        .filter_map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name()?.to_str()?;
            let fileno = name.strip_prefix("journalfile-1-")?.strip_suffix(".njf")?;
            Some((fileno.parse().unwrap(), fs::read(&path).unwrap()))
        })
        .collect();
    journals.sort();
    journals
}

// ---- a disk that fails

/// Runs a test of this file again in a process that cannot write files larger than `blocks` KiB.
fn with_file_limit(test: &str, dir: &Path, blocks: u32) {
    let output = Command::new("bash")
        .args([
            "-c",
            "trap '' XFSZ; ulimit -f \"$1\"; shift; exec \"$@\"",
            "bash",
        ])
        .arg(blocks.to_string())
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(DIR, dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}");
}

fn collect_much(tier: &Arc<dyn Tier>, start: Seconds, seconds: Seconds) {
    let mut collectors: Vec<_> = (0..109).map(|n| (n, collect(tier, n, 1))).collect();
    for time in start..start + seconds {
        for (n, collector) in &mut collectors {
            collector.store(gauge(time, sample(*n, time)));
        }
    }
}

#[test]
fn an_extent_that_cannot_be_written_goes_to_the_next_file() {
    if let Ok(dir) = std::env::var(DIR) {
        // files want to grow to 512 KiB, and cannot
        let (engine, tier) = open(EngineConfig {
            pages_per_extent: 30,
            ..config(dir, &[quota(40 << 20)])
        });
        let start = now() - 50_000;
        collect_much(&tier, start, 10_000);
        engine.flush();
        let statistics = engine.statistics().tiers[0];
        assert!(statistics.write_errors > 1, "{statistics:?}");
        assert_eq!(statistics.pages_lost, 0, "{statistics:?}");
        for n in 0..109 {
            assert_eq!(check(&tier, n, 0, i64::MAX, "limited"), 10_000);
        }
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let test = "an_extent_that_cannot_be_written_goes_to_the_next_file";
    with_file_limit(test, temp.path(), 400);
    // the pairs that dropped a write are read like all others
    let (engine, tier) = open(config(temp.path(), &[quota(40 << 20)]));
    for n in 0..109 {
        assert_eq!(check(&tier, n, 0, i64::MAX, "after the restart"), 10_000);
    }
    assert!(engine.statistics().tiers[0].files > 3);
}

#[test]
fn a_disk_that_takes_nothing_loses_the_samples_and_nothing_else() {
    if let Ok(dir) = std::env::var(DIR) {
        // enough for a new pair, and for nothing in it
        let (engine, tier) = open(config(dir, &[quota(40 << 20)]));
        let start = now() - 50_000;
        collect_much(&tier, start, 5000);
        let mut collector = collect(&tier, 5000, 1);
        for time in start..start + 100 {
            collector.store(gauge(time, sample(5000, time)));
        }
        engine.flush();
        // they stay in memory as long as there is room
        assert_eq!(engine.statistics().tiers[0].pages_lost, 0);
        assert_eq!(check(&tier, 1, 0, i64::MAX, "waiting"), 5000);
        engine.shutdown();
        let statistics = engine.statistics();
        let tier_statistics = statistics.tiers[0];
        assert!(tier_statistics.pages_lost > 400, "{statistics:?}");
        assert_eq!(statistics.dirty_bytes, 0);
        // failed pairs do not pile up
        assert!(tier_statistics.files <= 1, "{statistics:?}");
        assert!(tier.metric(&id(1)).is_none());
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let test = "a_disk_that_takes_nothing_loses_the_samples_and_nothing_else";
    with_file_limit(test, temp.path(), 8);
}
