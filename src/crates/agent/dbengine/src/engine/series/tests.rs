// SPDX-License-Identifier: GPL-3.0-or-later
//! Series of a real engine, in memory and on disk.

use std::cell::Cell;
use std::path::Path;

use nd_base::{Microseconds, SnFlags, StorageNumber};
use nd_storage::{Collector, Sample, Tier};

use super::super::{Engine, EngineConfig, TierConfig};
use super::*;

const GO_ON: Cancelled<'static> = &|| false;

fn config(dir: &Path, quota: u64) -> EngineConfig {
    let tier = TierConfig {
        max_disk_bytes: quota,
        max_retention: None,
    };
    EngineConfig {
        direct_io: false,
        available_memory: || None,
        ..EngineConfig::new(dir, vec![tier, tier])
    }
}

fn id(n: u128) -> uuid::Uuid {
    uuid::Uuid::from_u128(n + 1)
}

fn start() -> Seconds {
    (super::super::now_s() - 100_000) / 600 * 600
}

fn collect(engine: &Engine, tier: usize, metric: u128, cadence: u32) -> Box<dyn Collector> {
    let tier: Arc<dyn Tier> = engine.tier(tier).unwrap();
    tier.metric_or_create(&id(metric), cadence, 0)
        .collect(cadence, &tier.group(0))
}

/// A sample of `count` seconds with this mean.
fn sample(time: Seconds, value: f64, count: u32, is_counter: bool) -> Sample {
    let flags = match is_counter {
        true => SnFlags::NOT_ANOMALOUS.with(SnFlags::COUNTER_SOURCE),
        false => SnFlags::NOT_ANOMALOUS,
    };
    Sample {
        end_time: time as Microseconds * 1_000_000,
        sum: value * f64::from(count),
        min: value,
        max: value,
        count,
        anomaly_count: 0,
        flags,
    }
}

fn request(first: Seconds, last: Seconds, counter: bool) -> SeriesRequest {
    SeriesRequest {
        first,
        last,
        counter,
        tier: None,
        resolution: None,
    }
}

fn open(engine: &Engine, request: &SeriesRequest) -> Series {
    let series = engine.series(&id(0), request, None, GO_ON);
    series.unwrap().expect("there is data")
}

const OPTIONS: ReaderOptions = ReaderOptions {
    last: Seconds::MAX,
    only_ends: false,
    absolute: false,
};

/// All slots of all spans, read in runs.
fn read(
    series: &Series,
    reader: &mut SeriesReader,
    counter: bool,
) -> Result<Vec<(Seconds, Option<f64>)>, SlotError> {
    let mut slots = Vec::new();
    let mut sum = Counter::default();
    for i in 0..series.spans().len() {
        reader.open(i, GO_ON).map_err(SlotError::Read)?;
        reader.set_ahead(Some(i));
        loop {
            let page = match reader.next_page(i, 0, GO_ON).map_err(SlotError::Read)? {
                Found::End => break,
                Found::Hole(hole) => {
                    slots.push((hole.first, None));
                    continue;
                }
                Found::Page(page) => page,
            };
            let mut position = 0;
            while position < page.entries {
                let read =
                    reader.values(i, position, counter.then_some(&mut sum), 16, |at, v| {
                        let time =
                            Seconds::from(position + at as u32) * Seconds::from(page.cadence);
                        slots.push((page.first + time, v.map(|v| (v * 1e4).round() / 1e4)));
                    })?;
                position += read as u32;
            }
        }
    }
    Ok(slots)
}

fn replay(
    reader: &mut SeriesReader,
    span: usize,
    first: Seconds,
    last: Seconds,
) -> Vec<(Seconds, SlotState, f64)> {
    let mut slots = Vec::new();
    reader.replay_begin(span, first, last, GO_ON).unwrap();
    let run = Cell::new([None; 16]);
    while let Some((slot, more)) = reader
        .replay_next(
            span,
            None,
            16,
            |at, value| {
                let mut values = run.get();
                values[at] = value;
                run.set(values);
            },
            GO_ON,
        )
        .unwrap()
    {
        slots.push((slot.time, slot.state, slot.value));
        for (at, value) in run.get().iter().take(more).enumerate() {
            let time = slot.time + (at as Seconds + 1) * Seconds::from(slot.cadence);
            slots.push((time, SlotState::Number, value.unwrap()));
        }
    }
    slots
}

/// Tier 0 has two pages with a hole, and tier 1 is older.
fn two_tiers(engine: &Engine, start: Seconds, is_counter: bool) {
    let mut coarse = collect(engine, 1, 0, 10);
    for slot in 1..=12 {
        coarse.store(sample(start + slot * 10, 2.0, 10, is_counter));
    }
    let mut fine = collect(engine, 0, 0, 1);
    for time in (55..90).chain(101..=130) {
        if time == 101 {
            fine.flush();
        }
        fine.store(sample(start + time, 2.0, 1, is_counter));
    }
}

#[test]
fn a_series_goes_through_the_tiers() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), 0)).unwrap();
    let start = start();
    two_tiers(&engine, start, true);
    for on_disk in [false, true] {
        if on_disk {
            engine.flush();
        }
        let gauge = open(&engine, &request(1, Seconds::MAX, false));
        let spans = gauge.spans();
        assert_eq!((spans.len(), spans[0].tier, spans[1].tier), (2, 1, 0));
        assert_eq!((spans[0].first, spans[0].last), (start + 10, start + 54));
        assert_eq!((spans[0].boundary, spans[0].stored_to), (0, start + 120));
        assert_eq!((spans[1].first, spans[1].last), (start + 55, start + 130));

        // the coarse sample at 60 ends the older part of a counter
        let series = open(&engine, &request(1, Seconds::MAX, true));
        assert_eq!(series.spans()[0].boundary, 6);
        let mut reader = series.reader(&ReadGroup::new(), OPTIONS);
        let slots = read(&series, &mut reader, true).unwrap();
        // a page can go on after its span
        assert_eq!(slots[0], (start + 10, Some(20.0)));
        assert_eq!(slots[11], (start + 120, Some(240.0)));
        assert_eq!(slots[12], (start + 55, Some(242.0)));
        assert_eq!(slots[12 + 35], (start + 90, None));
        assert_eq!(slots.len(), 12 + 35 + 1 + 30);
        assert_eq!((reader.work().spans, reader.work().pages), (2, 3));
    }
    let only = |tier| {
        let request = SeriesRequest {
            tier: Some(tier),
            ..request(1, Seconds::MAX, false)
        };
        let series = engine.series(&id(0), &request, None, GO_ON).unwrap()?;
        Some(series.spans().iter().map(|s| s.tier).collect::<Vec<_>>())
    };
    assert_eq!(
        (only(0), only(1), only(2)),
        (Some(vec![0]), Some(vec![1]), None)
    );
    let coarser = SeriesRequest {
        resolution: Some(Resolution {
            max_cadence: 10,
            needed: start + 130,
            fine_tail: true,
        }),
        ..request(1, Seconds::MAX, false)
    };
    let series = open(&engine, &coarser);
    let tiers: Vec<_> = series
        .spans()
        .iter()
        .map(|s| (s.tier, s.last - start))
        .collect();
    assert_eq!(tiers, [(1, 120), (0, 130)]);
}

#[test]
fn a_counter_starts_where_its_page_says() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), 0)).unwrap();
    let start = start();
    let mut collector = collect(&engine, 0, 0, 1);
    for time in 1..=100 {
        collector.store(sample(start + time, 3.0, 1, true));
    }
    collector.flush();
    engine.flush();
    let series = open(&engine, &request(start + 50, Seconds::MAX, true));
    let mut reader = series.reader(&ReadGroup::new(), OPTIONS);
    reader.open(0, GO_ON).unwrap();
    let Ok(Found::Page(page)) = reader.next_page(0, 0, GO_ON) else {
        panic!("a page")
    };
    assert_eq!((page.first, page.entries), (start + 1, 100));
    let mut counter = Counter::default();
    let slot = reader.slot(0, 49, Some(&mut counter)).unwrap();
    assert_eq!((slot.time, slot.value), (start + 50, 150.0));
    assert_eq!(reader.work().skipped_counters, 49);

    // only read, then added
    let slot = reader.slot(0, 50, None).unwrap();
    assert!(slot.value.is_nan() && slot.state == SlotState::Number);
    assert_eq!(reader.take(&mut counter), Ok(153.0));
    let error = reader.take(&mut counter).unwrap_err();
    assert!(matches!(error, SlotError::Read(e) if e.cause == ReadCause::Descriptor));
}

#[test]
fn what_was_read_can_be_read_again() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), 0)).unwrap();
    let start = start();
    let mut collector = collect(&engine, 0, 0, 1);
    // 5 pages of 100 slots, with a hole after the third
    for time in (0..300).chain(310..510) {
        if [100, 200, 310, 410].contains(&time) {
            collector.flush();
        }
        collector.store(sample(start + time, time as f64, 1, false));
    }
    collector.flush();
    engine.flush();
    for only_ends in [false, true] {
        let series = open(&engine, &request(1, start + 509, false));
        let options = ReaderOptions {
            only_ends,
            ..OPTIONS
        };
        let mut reader = series.reader(&ReadGroup::new(), options);
        read(&series, &mut reader, false).unwrap();
        assert_eq!(reader.work().lookups, 5);
        let expected: Vec<_> = (50..300)
            .map(|t| (start + t, SlotState::Number, t as f64))
            .chain([(start + 300, SlotState::Hole, 0.0)])
            .chain((310..=450).map(|t| (start + t, SlotState::Number, t as f64)))
            .collect();
        let near = |slots: &[(Seconds, SlotState, f64)]| {
            assert_eq!(slots.len(), expected.len());
            for (slot, expected) in slots.iter().zip(&expected) {
                assert_eq!((slot.0, slot.1), (expected.0, expected.1));
                assert!(slot.1 == SlotState::Hole || (slot.2 - expected.2).abs() < 1e-3);
            }
        };
        near(&replay(&mut reader, 0, start + 50, start + 450));
        near(&replay(&mut reader, 0, start + 50, start + 450));
        // the three pages in the middle are read again: from the first and the last nothing was freed
        let again = if only_ends { 2 * 3 } else { 0 };
        assert_eq!(reader.work().lookups, 5 + again);

        // give up what is before 50, and look at the start again
        reader.release(0, start + 50, GO_ON).unwrap();
        assert!(!reader.replay_reached(0, start + 49));
        assert!(reader.replay_reached(0, start + 50));
        replay(&mut reader, 0, start + 50, start + 51);
        let skipped = reader.work().skipped;
        replay(&mut reader, 0, start + 50, start + 51);
        assert_eq!(reader.work().skipped, skipped, "the start is remembered");

        // slots that nobody used come again
        reader
            .replay_begin(0, start + 60, start + 90, GO_ON)
            .unwrap();
        let next = |reader: &mut SeriesReader| {
            let found = reader.replay_next(0, None, 4, |_, _| {}, GO_ON).unwrap();
            found.map(|(slot, more)| (slot.time - start, more))
        };
        assert_eq!(next(&mut reader), Some((60, 4)));
        reader.unread(0, true, 3);
        assert_eq!(next(&mut reader), Some((62, 4)));
        // a stop keeps the place
        reader.replay_stop(0, true);
        reader.replay_extend(0, start + 95).unwrap();
        assert_eq!(next(&mut reader), Some((67, 4)));
        let error = reader.replay_begin(0, start + 49, start + 60, GO_ON);
        assert_eq!(error.unwrap_err().cause, ReadCause::Descriptor);
    }
}

#[test]
fn a_replay_that_begins_in_a_hole_finds_it_each_time() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), 0)).unwrap();
    let start = start();
    let mut collector = collect(&engine, 0, 0, 1);
    for time in (0..10).chain(30..50) {
        if time == 30 {
            collector.flush();
        }
        collector.store(sample(start + time, 1.0, 1, false));
    }
    let series = open(&engine, &request(1, Seconds::MAX, false));
    let mut reader = series.reader(&ReadGroup::new(), OPTIONS);
    read(&series, &mut reader, false).unwrap();
    for first in [15, 20] {
        reader.release(0, start + first, GO_ON).unwrap();
        for _ in 0..2 {
            let slots = replay(&mut reader, 0, start + first, start + 49);
            assert_eq!((slots[0].0, slots[0].1), (start + first, SlotState::Hole));
            assert_eq!((slots[1].0, slots.len()), (start + 30, 21));
        }
    }
}

#[test]
fn a_page_with_one_sample_does_not_know_its_cadence() {
    let temp = tempfile::tempdir().unwrap();
    let start = start();
    {
        let engine = Engine::open(config(temp.path(), 0)).unwrap();
        let mut collector = collect(&engine, 1, 0, 10);
        for slot in 0..20 {
            collector.store(sample(start + slot * 10, 1.0, 10, false));
            if slot == 0 {
                collector.flush();
            }
        }
    }
    let engine = Engine::open(config(temp.path(), 0)).unwrap();
    let coarse = SeriesRequest {
        resolution: Some(Resolution {
            max_cadence: 10,
            needed: start + 100,
            fine_tail: false,
        }),
        ..request(1, start + 1000, false)
    };
    // it does not keep a coarse tier from being chosen
    assert_eq!(open(&engine, &coarse).spans()[0].last, start + 100);
}

#[test]
fn an_error_stays() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), 0)).unwrap();
    two_tiers(&engine, start(), false);
    let series = open(&engine, &request(1, Seconds::MAX, false));
    let mut reader = series.reader(&ReadGroup::new(), OPTIONS);
    let cause = |found: Result<Found, ReadError>| found.unwrap_err().cause;
    assert_eq!(cause(reader.next_page(0, 0, GO_ON)), ReadCause::Descriptor);
    reader.open(0, GO_ON).unwrap();
    assert_eq!(
        cause(reader.next_page(0, 0, &|| true)),
        ReadCause::Cancelled
    );
    assert_eq!(cause(reader.next_page(0, 0, GO_ON)), ReadCause::Cancelled);
    // another span can still be read
    reader.open(1, GO_ON).unwrap();
    assert!(matches!(reader.next_page(1, 0, GO_ON), Ok(Found::Page(_))));
}

#[test]
fn rotation_under_a_reader_is_an_error_and_not_a_hole() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), 2 << 20)).unwrap();
    let start = start();
    let mut collectors: Vec<_> = (0..109).map(|n| collect(&engine, 0, n, 1)).collect();
    let mut time = start;
    let mut collect = |seconds| {
        for _ in 0..seconds {
            time += 1;
            for (n, collector) in collectors.iter_mut().enumerate() {
                let noise = (time * 7919 + n as i64 * 104_729) % 99_991;
                collector.store(sample(time, noise as f64, 1, false));
            }
        }
        engine.flush();
    };
    collect(5000);
    let series = open(&engine, &request(1, start + 5000, false));
    let group = ReadGroup::new();
    let mut early = series.reader(&group, OPTIONS);
    early.open(0, GO_ON).unwrap();
    let Ok(Found::Page(page)) = early.next_page(0, 0, GO_ON) else {
        panic!("a page")
    };
    let mut late = series.reader(&group, OPTIONS);
    collect(20_000);
    assert!(engine.statistics().tiers[0].files_deleted > 2);
    // what was loaded stays, and the rest is gone
    assert!(
        early
            .values(0, page.entries - 1, None, 1, |_, _| {})
            .is_ok()
    );
    assert_eq!(
        early.next_page(0, 0, GO_ON).unwrap_err().cause,
        ReadCause::Expired
    );
    late.open(0, GO_ON).unwrap();
    assert_eq!(
        late.next_page(0, 0, GO_ON).unwrap_err().cause,
        ReadCause::Expired
    );
}

#[test]
fn a_group_reads_an_extent_once() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), 0)).unwrap();
    let start = start();
    for n in 0..50 {
        let mut collector = collect(&engine, 0, n, 1);
        for time in 0..1000 {
            collector.store(sample(start + time, (time + n as i64) as f64, 1, false));
        }
    }
    engine.flush();
    let group = ReadGroup::new();
    let series: Vec<_> = (0..50)
        .map(|n| engine.series(&id(n), &request(1, Seconds::MAX, false), None, GO_ON))
        .map(|series| series.unwrap().unwrap())
        .collect();
    // the writer leaves its pages in the cache
    engine.shared.cache.set_capacity(0, 0);
    let mut readers: Vec<_> = series.iter().map(|s| s.reader(&group, OPTIONS)).collect();
    readers[0].open(0, GO_ON).unwrap();
    readers[0].next_page(0, 0, GO_ON).unwrap();
    let read_once = engine.statistics().tiers[0].bytes_read;
    assert!(group.held_pages() >= 49);
    for (reader, series) in readers.iter_mut().zip(&series).skip(1) {
        let slots = read(series, reader, false).unwrap();
        assert_eq!(slots.len(), 1000);
    }
    let bytes_read = engine.statistics().tiers[0].bytes_read;
    assert!(
        bytes_read <= read_once * 3,
        "{bytes_read} after {read_once}"
    );
    drop(readers);
    assert_eq!(group.held_pages(), 0);
}

#[test]
fn the_finest_tier_can_be_in_memory() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), 0)).unwrap();
    let start = start();
    let mut coarse = collect(&engine, 1, 0, 10);
    for slot in 1..=30 {
        coarse.store(sample(start + slot * 10, 2.0, 10, true));
    }
    let numbers: Vec<_> = (0..2500)
        .map(|_| StorageNumber::pack(2.0, SnFlags::NOT_ANOMALOUS))
        .collect();
    let copy = MemorySamples::new(start + 201, 1, &numbers, Some(400.0)).unwrap();
    let request = request(1, Seconds::MAX, true);
    let series = engine.series(&id(0), &request, Some(copy), GO_ON);
    let series = series.unwrap().unwrap();
    let tiers: Vec<_> = series
        .spans()
        .iter()
        .map(|s| (s.tier, s.last - start))
        .collect();
    assert_eq!(tiers, [(1, 200), (0, 2700)]);
    let mut reader = series.reader(&ReadGroup::new(), OPTIONS);
    reader.open(1, GO_ON).unwrap();
    let mut counter = Counter::default();
    let mut last = None;
    let mut slots = 0;
    while let Found::Page(page) = reader.next_page(1, 0, GO_ON).unwrap() {
        for position in 0..page.entries {
            let slot = reader.slot(1, position, Some(&mut counter)).unwrap();
            last = Some((slot.time - start, slot.value));
            slots += 1;
        }
    }
    assert_eq!((slots, last), (2500, Some((2700, 400.0 + 5000.0))));
    // also for a metric that the disk does not know, and only for its times
    let copy = MemorySamples::presence(start, start + 9, 1);
    let series = engine.series(&id(77), &request, Some(copy), GO_ON);
    assert_eq!(series.unwrap().unwrap().spans().len(), 1);
    assert!(
        engine
            .series(&id(77), &request, None, GO_ON)
            .unwrap()
            .is_none()
    );
    assert!(MemorySamples::new(start, 1, &[], None).is_none());
}

#[test]
fn a_series_in_memory_needs_no_engine() {
    let start = start();
    let numbers = vec![StorageNumber::pack(2.0, SnFlags::NOT_ANOMALOUS); 2500];
    for counter in [None, Some(400.0)] {
        let samples = MemorySamples::new(start + 1, 1, &numbers, counter).unwrap();
        let request = request(start + 1001, Seconds::MAX, counter.is_some());
        let series = Series::from_memory(samples.clone(), &request);
        let series = series.unwrap().unwrap();
        assert_eq!(series.spans().len(), 1);
        let mut reader = series.reader(&ReadGroup::new(), OPTIONS);
        reader.open(0, GO_ON).unwrap();
        let mut total = Counter::default();
        let mut slots = Vec::new();
        while let Found::Page(page) = reader.next_page(0, 0, GO_ON).unwrap() {
            for position in 0..page.entries {
                let total = counter.is_some().then_some(&mut total);
                let slot = reader.slot(0, position, total).unwrap();
                slots.push((slot.time - start, slot.value));
            }
        }
        slots.retain(|(time, _)| *time > 1000);
        let value = |time: Seconds| counter.map_or(2.0, |c| c + 2.0 * time as f64);
        assert_eq!(slots.len(), 1500);
        assert!(slots.iter().all(|(time, v)| *v == value(*time)));
        let later = self::request(start + 2501, Seconds::MAX, false);
        assert!(Series::from_memory(samples, &later).unwrap().is_none());
    }
}
