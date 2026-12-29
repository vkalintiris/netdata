// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading files the C daemon wrote. The expected values are what its `/api/v1/data` answered.

mod common;

use common::*;
use nd_base::{SnFlags, StorageNumber};
use nd_dbengine::format::extent::DecodedExtent;
use nd_dbengine::format::journal_v1::{self, Transaction};
use nd_dbengine::format::{Compression, Datafile, FileKind, JournalV2};
use nd_dbengine::page::{Cursor, Page, PageType, Sample};

fn packed(value: f64) -> f64 {
    StorageNumber::pack(value, SnFlags::NOT_ANOMALOUS).unpack()
}

#[test]
fn journal_v2_of_c() {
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

#[test]
fn gorilla_extent_of_c() {
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", true)]);
    let journal =
        JournalV2::parse(fixture("gorilla-tier0", FileKind::JournalV2), 0, false).unwrap();
    let at = journal.find_pages(&plain(), 0, i64::MAX)[0];
    let datafile = Datafile::open(&dir, 1, 8192).unwrap();
    let bytes = datafile
        .read_extent(at.extent_offset, at.extent_size)
        .unwrap();
    let extent = DecodedExtent::decode(&bytes).unwrap();
    assert_eq!(extent.compression(), Compression::Zstd);

    let index = extent
        .descriptors()
        .iter()
        .position(|d| d.uuid == plain())
        .unwrap();
    let loaded = extent.load_page(index, 1, NOW).unwrap();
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

/// Every page of a fixture, checked against the plugin's formulas.
fn check_tier0(name: &str, kind: PageType) {
    let data = fixture(name, FileKind::Datafile);
    let journal = fixture(name, FileKind::Journal);
    let mut transactions = Vec::new();
    let replayed = journal_v1::replay(
        journal.len() as u64,
        |at, out| {
            out.copy_from_slice(&journal[at as usize..at as usize + out.len()]);
            Ok(out.len())
        },
        |t| transactions.push(t),
    );
    assert!(replayed.damage.is_empty());
    assert_eq!(transactions.len(), 1);
    let t: &Transaction = &transactions[0];
    assert_eq!(
        t.encode(),
        journal[4096..8192],
        "the block is C's, byte for byte"
    );

    let offset = t.extent_offset as usize;
    let extent = DecodedExtent::decode(&data[offset..offset + t.extent_size as usize]).unwrap();
    assert_eq!(extent.descriptors(), t.descriptors);
    let mut pages_checked = 0;
    for (index, descriptor) in extent.descriptors().iter().enumerate() {
        let loaded = extent.load_page(index, 1, NOW).unwrap();
        let page = loaded.page.unwrap();
        assert_eq!(page.kind(), kind);
        // gappy, the fifth dimension of the chart
        if index != 4 {
            continue;
        }
        let mut cursor = Cursor::new(&page, 0, 1);
        let first_i = if loaded.valid.unwrap().start_time_s == FIRST {
            2
        } else {
            let i = cursor.next(&page).unwrap().sum as u32;
            cursor = Cursor::new(&page, 0, 1);
            i
        };
        for i in first_i..first_i + u32::from(page.used()) {
            let point = cursor.next(&page).unwrap();
            if i % 7 == 0 {
                assert!(point.sum.is_nan(), "{descriptor:?} {i}");
            } else {
                assert_eq!(point.sum, packed(f64::from(i)));
            }
        }
        pages_checked += 1;
    }
    assert_eq!(pages_checked, 1);
}

#[test]
fn values_and_journal_blocks_of_c() {
    check_tier0("gorilla-tier0", PageType::Gorilla32);
    check_tier0("raw-tier0", PageType::Array32);
}

#[test]
fn tier1_points_of_c() {
    let (_temp, dir) = tier(&[(1, "tier1", true)]);
    let journal = JournalV2::parse(fixture("tier1", FileKind::JournalV2), 0, true).unwrap();
    let at = journal.find_pages(&plain(), 0, i64::MAX)[0];
    assert_eq!(at.update_every_s, 4);
    let bytes = Datafile::open(&dir, 1, 8192)
        .unwrap()
        .read_extent(at.extent_offset, at.extent_size)
        .unwrap();
    let extent = DecodedExtent::decode(&bytes).unwrap();
    let index = extent
        .descriptors()
        .iter()
        .position(|d| d.uuid == plain())
        .unwrap();
    let page = extent.load_page(index, 4, NOW).unwrap().page.unwrap();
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
    let read = |file: &str| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
            .join(file);
        std::fs::read_to_string(path).unwrap()
    };
    let csv = read("served.csv");
    let counters: std::collections::HashMap<i64, Vec<String>> = read("counters.csv")
        .lines()
        .skip(1)
        .map(|line| {
            let mut fields = line.split(',');
            let time = fields.next().unwrap().parse().unwrap();
            (time, fields.map(str::to_owned).collect())
        })
        .collect();
    let served: std::collections::HashMap<i64, Vec<Option<f64>>> = csv
        .lines()
        .skip(1)
        .map(|line| {
            let mut fields = line.split(',');
            let time = fields.next().unwrap().parse().unwrap();
            (time, fields.map(|f| f.trim().parse().ok()).collect())
        })
        .collect();

    let data = fixture(name, FileKind::Datafile);
    let mut transactions = Vec::new();
    let journal = fixture(name, FileKind::Journal);
    journal_v1::replay(
        journal.len() as u64,
        |at, out| {
            out.copy_from_slice(&journal[at as usize..at as usize + out.len()]);
            Ok(out.len())
        },
        |t| transactions.push(t),
    );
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
            let bytes = |page: &Page| {
                let mut bytes = vec![0; page.disk_len()];
                page.write_to(&mut bytes);
                bytes
            };
            assert_eq!(bytes(&again), bytes(&page));
            assert_eq!(bytes(&page).len(), descriptor.page_length as usize);
        }
    }
}

#[test]
fn counter_pages_of_c() {
    check_counters("counter-gorilla-tier0", PageType::Gorilla32, 1);
    check_counters("counter-raw-tier0", PageType::Array32, 1);
    check_counters("counter-tier1", PageType::ArrayTier1, 4);
}
