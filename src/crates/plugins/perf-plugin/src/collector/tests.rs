// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use nd_plugin::{PluginSink, Recorded, Recorder};
use nd_plugin_test::{Bench, TestDaemon};
use tempfile::TempDir;

use super::*;
use crate::args;
use crate::fake::{Fake, reading};

/// The charts after a baseline and one interval.
fn collected(words: &[&str], update_every: u32, fake: Fake) -> Result<Arc<Recorder>, Failure> {
    let (mut bench, _dir) = started(words, update_every, fake)?;
    bench.run(Perf::collect)?;
    assert!(bench.recorder.live().is_empty(), "there is no interval yet");
    bench.run(Perf::collect)?;
    Ok(bench.recorder)
}

/// The module over a fake kernel with one processor, listed in the file `online` of the directory.
fn started(
    words: &[&str],
    update_every: u32,
    fake: Fake,
) -> Result<(Bench<Perf<Fake>>, TempDir), Failure> {
    let mut events = BTreeSet::new();
    for word in words {
        assert!(args::select(word, &mut events));
    }
    let dir = tempfile::tempdir().unwrap();
    let online = dir.path().join("online");
    std::fs::write(&online, "0\n").unwrap();
    let env = nd_plugin_test::env(&MODULE, update_every, events);
    let perf = Perf::open(&env, fake, online)?;
    Ok((Bench::new(&env, perf), dir))
}

/// A counter that counted `count` events in an interval that it ran in full.
fn counting(fake: &mut Fake, event: Event, count: u64) {
    fake.readings.insert(
        (event.spec().config, 0),
        [Some(reading(0, 1, 1)), Some(reading(count, 2, 2))].into(),
    );
}

fn dimensions(chart: &Recorded) -> Vec<(&str, i32, i32, Option<i64>)> {
    chart
        .dimensions
        .iter()
        .map(|d| (d.id.as_str(), d.multiplier, d.divisor, d.value))
        .collect()
}

#[test]
fn charts_of_the_counters_that_are_open() {
    let mut fake = Fake::default();
    counting(&mut fake, Event::CpuCycles, 1000);
    counting(&mut fake, Event::Instructions, 2500);
    let refused = (Event::RefCpuCycles.spec().config, 0);
    fake.refused.push((refused, false, libc::ENOENT));
    fake.refused.push((refused, true, libc::ENOENT));

    let recorder = collected(&["cycles", "instructions"], 5, fake).unwrap();

    assert_eq!(
        recorder.live(),
        [
            "perf.cpu_cycles",
            "perf.instructions",
            "perf.instructions_per_cycle"
        ]
    );
    let cycles = recorder.chart("perf.cpu_cycles").unwrap();
    assert_eq!(cycles.context, "perf.cpu_cycles");
    assert_eq!(cycles.family, "hardware");
    assert_eq!(cycles.units, "cycles/s");
    assert_eq!(cycles.priority, 8800);
    assert_eq!(
        (cycles.plugin.as_str(), cycles.module.as_str()),
        ("perf.plugin", "")
    );
    assert_eq!(cycles.update_every, 5);
    assert_eq!(dimensions(&cycles), [("cpu", 1, 5, Some(1000))]);
    let ratio = recorder.chart("perf.instructions_per_cycle").unwrap();
    assert_eq!(dimensions(&ratio), [("ipc", 1, 100, Some(250))]);
}

#[test]
fn writes_go_down_and_software_counts_are_not_divided() {
    let mut fake = Fake::default();
    // The fake knows counters by `config`, which no other one selected here shares with these.
    counting(&mut fake, Event::CpuMigrations, 7);
    counting(&mut fake, Event::L1dWriteMiss, 8);

    let recorder = collected(&["migrations", "L1D"], 2, fake).unwrap();

    let migrations = recorder.chart("perf.migrations").unwrap();
    assert_eq!(dimensions(&migrations), [("migrations", 1, 1, Some(7))]);
    let cache = recorder.chart("perf.l1d_cache").unwrap();
    assert_eq!(
        dimensions(&cache),
        [
            ("read_access", 1, 2, None),
            ("read_misses", 1, 2, None),
            ("write_access", -1, 2, None),
            ("write_misses", -1, 2, Some(8)),
        ]
    );
}

#[test]
fn no_ratio_without_cycles() {
    let mut fake = Fake::default();
    counting(&mut fake, Event::CpuCycles, 0);
    counting(&mut fake, Event::Instructions, 5);

    let recorder = collected(&["cycles", "instructions"], 1, fake).unwrap();

    assert!(recorder.chart("perf.instructions_per_cycle").is_none());
}

#[test]
fn without_any_counter_the_module_is_disabled() {
    let mut fake = Fake::default();
    let refused = (Event::Instructions.spec().config, 0);
    fake.refused.push((refused, false, libc::EACCES));

    let result = collected(&["instructions"], 1, fake);

    assert!(matches!(result, Err(Failure::Disable(_))));
}

#[test]
fn the_counters_are_opened_again_when_processors_change() {
    let mut fake = Fake::default();
    counting(&mut fake, Event::CpuMigrations, 7);
    let (mut bench, dir) = started(&["migrations"], 1, fake).unwrap();
    let config = Event::CpuMigrations.spec().config;
    for (cpu, count) in [(0, 3), (2, 4)] {
        bench.part.kernel.readings.insert(
            (config, cpu),
            [Some(reading(0, 1, 1)), Some(reading(count, 2, 2))].into(),
        );
    }
    std::fs::write(dir.path().join("online"), "0,2\n").unwrap();

    bench.run(Perf::collect).unwrap();
    assert!(
        bench.recorder.live().is_empty(),
        "no interval of the new counters yet"
    );
    bench.run(Perf::collect).unwrap();

    let chart = bench.recorder.chart("perf.migrations").unwrap();
    assert_eq!(chart.value("migrations"), Some(7));
    assert_eq!(bench.part.kernel.log.borrow().closed, [(config, 0)]);
}

/// What the daemon refuses would disable the plugin.
#[test]
fn the_daemon_takes_it() {
    let daemon = TestDaemon::new();
    let mut fake = Fake::default();
    counting(&mut fake, Event::CpuCycles, 1000);
    counting(&mut fake, Event::Instructions, 2500);
    let (bench, _dir) = started(&["cycles", "instructions"], 1, fake).unwrap();
    let mut bench = bench.with_sink(PluginSink::to(daemon.clone()));
    for _ in 0..2 {
        bench.run(Perf::collect).unwrap();
    }
    assert!(daemon.charts().contains(&"perf.cpu_cycles".to_owned()));
}
