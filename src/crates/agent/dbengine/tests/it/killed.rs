// SPDX-License-Identifier: GPL-3.0-or-later
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::Duration;

use nd_base::now_s;
use nd_dbengine::EngineConfig;
use nd_test::{Random, Running};

use crate::support::*;

const CHILD_METRICS: u128 = 150;
/// What the child says when its files have the first samples of this run.
const WRITTEN: &str = "samples are on disk";

/// The process that is killed: it collects as fast as it can, each metric from where its files end.
fn collect_until_killed(dir: &str) -> ! {
    let (engine, tier) = open(config(dir, &[quota(3 << 20)]));
    let start = now_s() - 5_000_000;
    let mut collectors: Vec<_> = (0..CHILD_METRICS)
        .map(|n| {
            let next = tier.retention(&id(n)).map_or(start, |r| r.last + 1);
            (n, next, collect(&tier, n, 1))
        })
        .collect();
    let mut is_told = false;
    loop {
        for (n, next, collector) in &mut collectors {
            collector.store(gauge(*next, sample(*n, *next)));
            *next += 1;
        }
        if !is_told && engine.statistics().tiers[0].extents_written > 0 {
            println!("{WRITTEN}");
            is_told = true;
        }
    }
}

#[test]
fn a_daemon_that_is_killed_loses_only_what_was_in_memory() {
    if let Some(dir) = nd_test::part() {
        collect_until_killed(&dir);
    }
    let temp = tempfile::tempdir().unwrap();
    let mut random = Random::new(1);
    let mut lasts = vec![0; CHILD_METRICS as usize];
    // the newest datafile that had pages of a metric: rotation takes a metric with it
    let mut newest_file = vec![0; CHILD_METRICS as usize];
    for round in 0..25 {
        let mut command = nd_test::this_test!().as_part(temp.path().to_str().unwrap());
        command.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = Running::start(&mut command);
        // some die while they still read the files of those before
        if round % 4 != 3 {
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut lines = lines.map_while(Result::ok);
            assert!(lines.any(|line| line == WRITTEN), "the child has ended");
        }
        // any moment will do
        thread::sleep(Duration::from_micros(random.of(0..150_000)));
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "the child ends only by the kill"
        );
        drop(child);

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

/// The disk has the journals, and the datafiles lack their ends or have zeros there.
#[test]
fn a_loss_of_power_that_took_the_ends_of_datafiles_leaves_gaps() {
    const METRICS: u128 = 60;
    const LENGTH: i64 = 6000;
    let start = now_s() - 50_000;
    let collect_from = |tier: &_, start| {
        let mut collectors: Vec<_> = (0..METRICS).map(|n| collect(tier, n, 1)).collect();
        store(&mut collectors, start..start + LENGTH, sample);
    };
    for zeros in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let config = || EngineConfig {
            pages_per_extent: 10,
            direct_io: true,
            ..config(temp.path(), &[quota(20 << 20)])
        };
        let (engine, tier) = open(config());
        collect_from(&tier, start);
        engine.flush();
        assert!(engine.statistics().tiers[0].files > 2);
        drop((engine, tier));
        for entry in fs::read_dir(temp.path().join("dbengine")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|extension| extension == "ndf") {
                let file = fs::OpenOptions::new().write(true).open(path).unwrap();
                let size = file.metadata().unwrap().len();
                file.set_len(size / 2 / 4096 * 4096).unwrap();
                if zeros {
                    file.set_len(size).unwrap();
                }
            }
        }
        // new extents take the places of those that are lost, and a later start reads both
        for next in [Some(start + 10_000), None] {
            let (engine, tier) = open(config());
            if let Some(next) = next {
                collect_from(&tier, next);
                engine.flush();
            }
            let mut known = 0;
            for n in 0..METRICS {
                for (time, value) in values(&tier, n, start, start + LENGTH - 1) {
                    if let Some(value) = value {
                        assert_eq!(value, sample(n, time));
                        known += 1;
                    }
                }
                let after = start + 10_000;
                let new = check(&tier, n, after, after + LENGTH - 1, "collected later");
                assert_eq!(new as i64, LENGTH);
            }
            let all = METRICS as i64 * LENGTH;
            assert!(known > all / 5 && known < all * 4 / 5, "{known} of {all}");
        }
    }
}
