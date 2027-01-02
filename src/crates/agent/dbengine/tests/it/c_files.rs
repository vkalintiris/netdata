// SPDX-License-Identifier: GPL-3.0-or-later
//! The expected values are what `/api/v1/data` of the C daemon answered.

use std::collections::HashMap;
use std::fs;

use nd_base::{SnFlags, StorageNumber};
use nd_dbengine::Engine;
use nd_dbengine::format::extent::{DecodedExtent, LoadedPage};
use nd_dbengine::format::{Compression, Extents, FileKind, JournalV2, TierDir};
use nd_dbengine::page::{Cursor, Page, PageType, Sample};
use nd_storage::Priority;
use nd_test::wait_for;

use crate::fixtures::*;
use crate::support::{config, page_bytes, quota, rate};

fn packed(value: f64) -> f64 {
    StorageNumber::pack(value, SnFlags::NOT_ANOMALOUS).unpack()
}

#[test]
fn the_index_that_c_wrote_finds_its_pages() {
    let v1 = fixture("gorilla-tier0", FileKind::Journal);
    let journal = JournalV2::parse(
        fixture("gorilla-tier0", FileKind::JournalV2),
        v1.len() as u64,
        true,
    )
    .unwrap();
    let header = journal.header();
    assert_eq!(
        (header.metric_count, header.extent_count, header.page_count),
        (8, 1, 8)
    );
    assert_eq!(
        (journal.first_time_s(), journal.last_time_s()),
        (FIRST, FIRST + 108)
    );
    assert_eq!(journal.total_samples(), (8 * 109, false));
    assert_eq!(journal.samples(), Some(vec![109; 8]));
    assert!(journal.metrics().map(|m| m.uuid).is_sorted());

    let found = journal.find_pages(&plain(), FIRST + 50, FIRST + 60);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].extent_offset, found[0].update_every_s), (4096, 1));
    assert!(
        journal
            .find_pages(&plain(), FIRST + 109, FIRST + 200)
            .is_empty()
    );
    assert!(journal.find_pages(&[0; 16], 0, i64::MAX).is_empty());
}

/// The page that the index of a fixture finds first for `plain`, with its interval and the compression of its extent.
fn first_page_of_plain(name: &str) -> (u32, Compression, LoadedPage) {
    let (_temp, dir) = tier(&[(1, name, true)]);
    let journal = JournalV2::parse(fixture(name, FileKind::JournalV2), 0, true).unwrap();
    let at = journal.find_pages(&plain(), 0, i64::MAX)[0];
    let bytes = Extents::open(&dir, 1)
        .unwrap()
        .read(at.extent_offset, at.extent_size)
        .unwrap();
    let extent = DecodedExtent::decode(&bytes).unwrap();
    let mut pages = extent.descriptors().iter();
    let index = pages.position(|d| d.uuid == plain()).unwrap();
    let loaded = extent.load_page(index, at.update_every_s, NOW).unwrap();
    (at.update_every_s, extent.compression(), loaded)
}

#[test]
fn an_extent_that_c_wrote_has_its_samples() {
    let (update_every, compression, loaded) = first_page_of_plain("gorilla-tier0");
    assert_eq!((update_every, compression), (1, Compression::Zstd));
    let valid = loaded.valid.unwrap();
    assert_eq!(
        (
            valid.start_time_s,
            valid.end_time_s,
            valid.update_every_s,
            valid.entries
        ),
        (FIRST, FIRST + 108, 1, 109)
    );
    let page = loaded.page.unwrap();
    assert_eq!(page.kind(), PageType::Gorilla32);
    let mut cursor = Cursor::new(&page, 0, 1);
    for i in 0..109 {
        let point = cursor.next(&page).unwrap();
        assert_eq!(point.sum, packed(f64::from(i + 2)));
        assert_eq!(point.anomaly_count, 0);
    }
    assert!(cursor.next(&page).is_none());
}

/// What the plugin gave to the first seven dimensions at `i`. The eighth is a counter.
fn collected(dimension: usize, i: i64) -> Option<f64> {
    Some(match dimension {
        0 => i as f64,
        1 => -(37 * i % 4096) as f64,
        2 => (7919 * i % 100_003) as f64 / 1000.0,
        3 => (104_729 * i % 999_983) as f64 * 1e6,
        4 if i % 7 == 0 => return None,
        4 => i as f64,
        5 => 0.0,
        _ => 12345.0,
    })
}

/// The pages of a fixture, checked against the formulas of the plugin.
fn check_tier0(name: &str, kind: PageType) {
    let data = fixture(name, FileKind::Datafile);
    let journal = fixture(name, FileKind::Journal);
    let (transactions, replayed) = replay(&journal);
    assert!(replayed.damage.is_empty());
    let [t] = &transactions[..] else {
        panic!("one extent")
    };
    assert_eq!(
        t.encode(),
        journal[4096..8192],
        "the block is C's, byte for byte"
    );

    let offset = t.extent_offset as usize;
    let extent = DecodedExtent::decode(&data[offset..offset + t.extent_size as usize]).unwrap();
    assert_eq!(extent.descriptors(), t.descriptors);
    assert_eq!(extent.descriptors().len(), 8);
    let page = |index| {
        let loaded = extent.load_page(index, 1, NOW).unwrap();
        (loaded.valid.unwrap().start_time_s, loaded.page.unwrap())
    };
    // the first dimension is `i` itself
    let (start, plain) = page(0);
    let first = Cursor::new(&plain, 0, 1).next(&plain).unwrap().sum as i64;
    for dimension in 0..7 {
        let (time, page) = page(dimension);
        assert_eq!(page.kind(), kind);
        let mut cursor = Cursor::new(&page, 0, 1);
        for i in (first + time - start..).take(page.used().into()) {
            let sum = cursor.next(&page).unwrap().sum;
            let found = (!sum.is_nan()).then_some(sum);
            let expected = collected(dimension, i).map(packed);
            assert_eq!(found, expected, "{name}, dimension {dimension}, {i}");
        }
    }
}

#[test]
fn every_sample_and_journal_block_that_c_wrote_is_read() {
    check_tier0("gorilla-tier0", PageType::Gorilla32);
    check_tier0("raw-tier0", PageType::Array32);
}

#[test]
fn points_of_tier_1_have_sum_minimum_maximum_and_count() {
    let (update_every, _, loaded) = first_page_of_plain("tier1");
    assert_eq!(update_every, 4);
    let page = loaded.page.unwrap();
    assert_eq!((page.kind(), page.used()), (PageType::ArrayTier1, 27));
    let mut cursor = Cursor::new(&page, 0, 1);
    // the window of the first point holds the samples 2 and 3, the next ones four each
    let first = cursor.next(&page).unwrap();
    assert_eq!(
        (first.sum, first.min, first.max, first.count),
        (5.0, 2.0, 3.0, 2)
    );
    let second = cursor.next(&page).unwrap();
    assert_eq!(
        (second.sum, second.min, second.max, second.count),
        (22.0, 4.0, 7.0, 4)
    );
}

/// Counter pages of a C daemon built from sjr-health (revision 5e09cda807), against what its `/api/v1/data` served:
/// `plain` = 50i(i+1), `mirrored` = 250i with a multiplier of -1 and `resets`, back to zero every 20 seconds, are
/// incremental; `gauge` = i is not. Every 13th second was not collected.
///
/// `counters.csv` holds, for every slot of the pages, the counter of the three incremental metrics as C reconstructs
/// it, `gap` for a slot without a value and `reset` where it restarted. A program made of C's `pgd_decode_number`,
/// `pgd_decode_tier1`, `storage_counter_fold` and `gorilla.cc` (revision 5e09cda807) printed it from the datafile.
fn check_counters(name: &str, kind: PageType, update_every_s: u32) {
    let read = |file: &str| fs::read_to_string(fixture_dir(name).join(file)).unwrap();
    let csv = read("served.csv");
    let counters: HashMap<i64, Vec<String>> = read("counters.csv")
        .lines()
        .skip(1)
        .map(|line| {
            let mut fields = line.split(',');
            let time = fields.next().unwrap().parse().unwrap();
            (time, fields.map(str::to_owned).collect())
        })
        .collect();
    let served: HashMap<i64, Vec<Option<f64>>> = csv
        .lines()
        .skip(1)
        .map(|line| {
            let mut fields = line.split(',');
            let time = fields.next().unwrap().parse().unwrap();
            (time, fields.map(|f| f.trim().parse().ok()).collect())
        })
        .collect();

    let data = fixture(name, FileKind::Datafile);
    let (transactions, _) = replay(&fixture(name, FileKind::Journal));
    let [t] = &transactions[..] else {
        panic!("one extent")
    };
    let offset = t.extent_offset as usize;
    let extent = DecodedExtent::decode(&data[offset..offset + t.extent_size as usize]).unwrap();
    assert_eq!(extent.descriptors().len(), 4);

    for (column, descriptor) in extent.descriptors().iter().enumerate() {
        let gauge = column == 3;
        // the known frequency is wrong on purpose: counter pages have their own
        let known = if gauge { update_every_s } else { 7 };
        let loaded = extent.load_page(column, known, NOW).unwrap();
        let (valid, page) = (loaded.valid.unwrap(), loaded.page.unwrap());
        assert_eq!(page.kind(), kind.for_counter(!gauge));
        assert_eq!(valid.update_every_s, update_every_s);
        assert_eq!(valid.entries, u64::from(page.used()));

        let mut cursor = Cursor::new(&page, 0, update_every_s);
        let mut again = Page::new(page.kind(), page.used());
        let (mut compared, mut resets) = (0, 0);
        for slot in 0..u32::from(page.used()) {
            let point = cursor.next(&page).unwrap();
            assert!(!point.flags.contains(SnFlags::COUNTER_INVALID));
            let time = valid.start_time_s + i64::from(slot) * i64::from(update_every_s);
            let expected = served.get(&time).and_then(|row| row[column]);
            if gauge {
                // the only gap of the raw session, a second C served no row for
                assert_eq!(
                    point.sum.is_nan(),
                    !served.contains_key(&time)
                        && name == "counter-raw-tier0"
                        && time == 1_798_568_502,
                    "{name} {time}"
                );
                assert!(point.counter.is_nan());
            } else {
                let (counter, reset) = match counters[&time][column].split_once(' ') {
                    Some((counter, _)) => (counter, true),
                    None => (counters[&time][column].as_str(), false),
                };
                assert_eq!(
                    point.flags.contains(SnFlags::RESET),
                    reset,
                    "{name} {column} {time}"
                );
                if counter == "gap" {
                    assert!(
                        point.sum.is_nan() && point.counter.is_nan(),
                        "{name} {column} {time}"
                    );
                    assert!(point.flags.contains(SnFlags::HAS_GAP));
                    assert!(!point.flags.contains(SnFlags::COUNTER_VALUE_VALID));
                } else {
                    let counter: f64 = counter.parse().unwrap();
                    assert_eq!(point.counter, counter, "{name} {column} {time}");
                    assert!(point.flags.contains(SnFlags::COUNTER_VALUE_VALID));
                }
            }
            if let Some(expected) = expected {
                let average = point.sum / f64::from(point.count);
                assert!(
                    (average - expected).abs() <= expected.abs() * 1e-6 + 1e-6,
                    "{name} {column} {time}: {average} {expected}"
                );
                compared += 1;
            }
            if point.flags.contains(SnFlags::RESET) {
                resets += 1;
            }
            let sample = Sample {
                value: point.sum,
                min: point.min,
                max: point.max,
                count: point.count,
                anomaly_count: point.anomaly_count,
                flags: point.flags,
            };
            again.append(slot, sample).unwrap();
        }
        assert!(compared * update_every_s > 60, "{name} {column} {compared}");
        assert_eq!(resets > 0, column == 2, "{name} {column}");

        // collected here, the same samples give the same page. The links of gorilla buffers are pointers in C.
        if !page.kind().is_gorilla() {
            let anchor = page.counter_anchor();
            assert!(anchor.is_none_or(|a| a == 0.0));
            assert_eq!(page_bytes(&again), page_bytes(&page));
            assert_eq!(page_bytes(&page).len(), descriptor.page_length as usize);
        }
    }
}

#[test]
fn counters_go_on_as_c_reconstructs_them() {
    check_counters("counter-gorilla-tier0", PageType::Gorilla32, 1);
    check_counters("counter-raw-tier0", PageType::Array32, 1);
    check_counters("counter-tier1", PageType::ArrayTier1, 4);
}

/// Files that C recorded: the engine reads them, and collection goes on where C has stopped.
#[test]
fn files_of_c_are_served_and_continued() {
    for (fixture, tier_number) in [
        ("counter-gorilla-tier0", 0),
        ("counter-raw-tier0", 0),
        ("counter-tier1", 1),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let name = ["dbengine", "dbengine-tier1"][tier_number];
        let dir = temp.path().join(name);
        fs::create_dir(&dir).unwrap();
        copy_fixture(fixture, &dir);
        // the metrics of the fixture, from its recovery
        let copy = tempfile::tempdir().unwrap();
        copy_fixture(fixture, copy.path());
        let (_, table) = run(&TierDir::new(copy.path(), false), tier_number);

        let engine = Engine::open(config(temp.path(), &[quota(0), quota(0)])).unwrap();
        let tier = engine.tier(tier_number).unwrap();
        let mut counters = 0;
        for (uuid, retention) in &table.0 {
            let uuid = uuid::Uuid::from_bytes(*uuid);
            let metric = tier.metric(&uuid).unwrap();
            assert_eq!(metric.retention().unwrap().first, retention.first_time_s);
            assert_eq!(metric.retention().unwrap().last, retention.last_time_s);
            let mut cursor = metric.query(0, i64::MAX, Priority::Normal);
            let mut last = None;
            let mut previous = retention.first_time_s - 1;
            while let Some(point) = cursor.next() {
                assert!(point.end_time > previous);
                previous = point.end_time;
                last = Some(point);
            }
            assert_eq!(previous, retention.last_time_s, "{fixture}");
            let last = last.unwrap();
            if !last.flags.contains(SnFlags::COUNTER_VALUE_VALID) {
                continue;
            }
            counters += 1;
            let update_every = metric.update_every();
            let mut time = retention.last_time_s;
            let mut collector = metric.collect(update_every, &tier.group(0));
            // while the disk is slow to tell the counter, the samples are stored without it
            let next = wait_for("the counter of C", || {
                time += i64::from(update_every);
                collector.store(rate(time, 1.0));
                let stored = metric.query(time, time, Priority::Normal).next().unwrap();
                let is_known = stored.flags.contains(SnFlags::COUNTER_VALUE_VALID);
                is_known.then_some(stored)
            });
            let grown = (time - retention.last_time_s) as f64;
            assert_eq!(next.counter, last.counter + grown, "{fixture}");
        }
        assert!(counters > 0, "{fixture}");
    }
}
