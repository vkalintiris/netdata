// SPDX-License-Identifier: GPL-3.0-or-later
//! Page codecs. Gorilla vectors were made with C's `gorilla_writer_write` and `gorilla_writer_serialize`
//! (libnetdata/gorilla/gorilla.cc) compiled on their own, with `next` rewritten to 0 or 1.

use nd_base::{SnFlags, StorageNumber, StoragePoint};
use nd_dbengine::page::gorilla::{BUFFER_BYTES, Gorilla, Reader};
use nd_dbengine::page::{AppendError, Cursor, Page, PageType, Sample};

fn lcg(x: &mut u32) -> u32 {
    *x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *x
}

fn dataset(kind: &str, n: u32) -> Vec<u32> {
    let mut x = 1;
    let mut worst = 0u32;
    (0..n)
        .map(|i| {
            let random = lcg(&mut x);
            match kind {
                "counting" => i / 3,
                "random" => random,
                "steps" => 0x0100_0000 + (random >> 28),
                // the leading zeros change on every value
                _ => {
                    worst ^= if i % 2 == 0 { 0x8000_0001 } else { 0x4000_0001 };
                    worst
                }
            }
        })
        .collect()
}

fn encode(values: &[u32]) -> Vec<u8> {
    let mut gorilla = Gorilla::new();
    for &v in values {
        gorilla.push(v);
    }
    let mut bytes = vec![0; gorilla.byte_len()];
    gorilla.write_to(&mut bytes);
    bytes
}

fn decode(bytes: &[u8]) -> Vec<u32> {
    let gorilla = Gorilla::from_bytes(bytes).expect("a valid chain");
    let mut reader = Reader::new(&gorilla);
    (0..gorilla.entries())
        .map(|_| reader.read(&gorilla).expect("a value"))
        .collect()
}

#[test]
fn gorilla_bytes_match_c() {
    for (kind, n, length, crc) in [
        ("counting", 1024, 512, 0x9bb4_abd8u32),
        ("random", 1024, 5120, 0xe83d_96df),
        ("worst", 1024, 5120, 0x7823_9ec8),
        ("steps", 1024, 1536, 0x9482_da76),
        ("random", 3, 512, 0x5076_eddb),
        ("counting", 1, 512, 0x7d87_a5b4),
    ] {
        let values = dataset(kind, n);
        let bytes = encode(&values);
        assert_eq!(bytes.len(), length, "{kind} {n}");
        assert_eq!(crc32fast::hash(&bytes), crc, "{kind} {n}");
        assert_eq!(decode(&bytes), values, "{kind} {n}");
    }
}

#[test]
fn gorilla_rejects_what_c_rejects() {
    let bytes = encode(&dataset("random", 300));
    assert!(Gorilla::from_bytes(&[]).is_none());
    assert!(Gorilla::from_bytes(&bytes[..511]).is_none());
    // the chain continues past the end
    assert!(Gorilla::from_bytes(&bytes[..BUFFER_BYTES]).is_none());
    // a buffer claiming all its bits
    let mut broken = bytes.clone();
    broken[12..16].copy_from_slice(&3968u32.to_le_bytes());
    assert!(Gorilla::from_bytes(&broken).is_none());
    // a chain that ends early is accepted
    let mut short = bytes.clone();
    short[0..8].fill(0);
    let gorilla = Gorilla::from_bytes(&short).unwrap();
    assert_eq!(gorilla.byte_len(), BUFFER_BYTES);
    // entries beyond the bits stop the reader
    let mut lying = short[..BUFFER_BYTES].to_vec();
    lying[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    let gorilla = Gorilla::from_bytes(&lying).unwrap();
    let mut reader = Reader::new(&gorilla);
    assert!((0..1000).map_while(|_| reader.read(&gorilla)).count() < 200);
}

#[test]
fn a_reader_follows_a_growing_page() {
    let mut page = Page::new(PageType::Gorilla32, 1024);
    page.append(0, Sample::of(1.0, SnFlags::NOT_ANOMALOUS))
        .unwrap();
    let mut gorilla = Gorilla::new();
    gorilla.push(7);
    let mut reader = Reader::new(&gorilla);
    assert_eq!(reader.read(&gorilla), Some(7));
    assert_eq!(reader.read(&gorilla), None);
    let values = dataset("random", 400);
    for &v in &values {
        gorilla.push(v);
    }
    for &v in &values {
        assert_eq!(reader.read(&gorilla), Some(v));
    }
}

fn filled(kind: PageType, n: u16) -> Page {
    let mut page = Page::new(kind, n);
    for slot in 0..n {
        let sample = if slot % 5 == 4 {
            Sample::GAP
        } else {
            let flags = if slot % 2 == 0 {
                SnFlags::NOT_ANOMALOUS
            } else {
                SnFlags::NONE
            };
            Sample {
                value: f64::from(slot) * 1.5,
                min: -1.0,
                max: f64::from(slot),
                count: 4,
                anomaly_count: u32::from(slot % 2),
                flags,
            }
        };
        page.append(u32::from(slot), sample).unwrap();
    }
    page
}

#[test]
fn pages_survive_the_disk_form() {
    for (kind, n) in [
        (PageType::Array32, 1024),
        (PageType::ArrayTier1, 128),
        (PageType::Gorilla32, 1024),
    ] {
        let page = filled(kind, n);
        let mut bytes = vec![0; page.disk_len()];
        page.write_to(&mut bytes);
        let loaded = Page::from_disk(kind, &bytes).unwrap();
        assert_eq!((loaded.used(), loaded.slots()), (n, n));

        for start in [0, 3, u32::from(n) - 1] {
            let mut live = Cursor::new(&page, start, 1);
            let mut stored = Cursor::new(&loaded, start, 1);
            for slot in start..u32::from(n) {
                let a = live.next(&page).unwrap();
                let b = stored.next(&loaded).unwrap();
                assert_eq!(a.sum.to_bits(), b.sum.to_bits(), "{kind:?} {slot}");
                assert_eq!(
                    (a.count, a.anomaly_count, a.flags),
                    (b.count, b.anomaly_count, b.flags)
                );
                if slot % 5 == 4 {
                    assert!(a.sum.is_nan());
                    assert_eq!(a.anomaly_count, 0);
                } else if kind == PageType::ArrayTier1 {
                    assert_eq!(a.sum, f64::from(slot) * 1.5);
                    assert_eq!((a.min, a.max, a.count), (-1.0, f64::from(slot), 4));
                } else {
                    let number = StorageNumber::pack(f64::from(slot) * 1.5, SnFlags::NONE);
                    assert_eq!(a.sum, number.unpack());
                    assert_eq!(a.anomaly_count, slot % 2);
                }
            }
            assert!(live.next(&page).is_none());
        }
        // from everywhere, also from the ends of the buffers of Gorilla
        let mut all = Cursor::new(&loaded, 0, 1);
        for start in 0..u32::from(n) {
            let point = Cursor::new(&loaded, start, 1).next(&loaded).unwrap();
            let expected = all.next(&loaded).unwrap();
            assert_eq!(
                point.sum.to_bits(),
                expected.sum.to_bits(),
                "{kind:?} {start}"
            );
        }
        assert!(Cursor::new(&page, u32::from(n), 1).next(&page).is_none());
    }
}

#[test]
fn page_rules() {
    let mut page = Page::new(PageType::Array32, 3);
    assert!(page.is_empty());
    assert_eq!(page.disk_len(), 0);
    page.append(0, Sample::GAP).unwrap();
    assert!(page.is_empty(), "gaps only");
    assert_eq!(page.disk_len(), 4, "array pages store the used slots");
    assert_eq!(
        page.append(0, Sample::GAP),
        Err(AppendError::Misaligned {
            used: 1,
            expected: 0
        })
    );
    // an anomalous zero is a value, not a gap
    page.append(1, Sample::of(0.0, SnFlags::NONE)).unwrap();
    assert!(!page.is_empty());
    page.append(2, Sample::GAP).unwrap();
    assert_eq!(page.append(3, Sample::GAP), Err(AppendError::Full));

    let mut loaded = Page::from_disk(PageType::Array32, &[0; 8]).unwrap();
    assert_eq!(loaded.append(2, Sample::GAP), Err(AppendError::ReadOnly));
    assert!(Page::from_disk(PageType::ArrayTier1, &[0; 15]).is_none());
    assert!(Page::from_disk(PageType::ArrayTier1, &[0; 17]).is_none());
    assert!(Page::from_disk(PageType::Array32, &[0; 65536]).is_none());
    assert!(Page::from_disk(PageType::Gorilla32, &[0; 4]).is_none());
}

const COUNTERS: [PageType; 3] = [
    PageType::Array32Counter,
    PageType::ArrayTier1Counter,
    PageType::Gorilla32Counter,
];

fn disk(page: &Page) -> Vec<u8> {
    let mut bytes = vec![0; page.disk_len()];
    page.write_to(&mut bytes);
    bytes
}

/// The scenario and the expected values of C's `page_test.cc` (sjr-health, revision 5e09cda807).
#[test]
fn counter_pages_follow_the_counter() {
    let ok = SnFlags::NOT_ANOMALOUS;
    let reset = SnFlags::RESET.with(ok);
    for kind in COUNTERS {
        let coarse = kind == PageType::ArrayTier1Counter;
        let first = Sample {
            value: if coarse { -200_000.0 } else { -2.0 },
            count: if coarse { 100_000 } else { 1 },
            ..Sample::of(-2.0, ok)
        };
        let gap = Sample {
            count: 0,
            ..Sample::of(f64::NAN, reset)
        };
        let mut page = Page::new_counter(kind, 8, 100.0);
        for (slot, sample) in [first, gap, Sample::of(4.0, ok), Sample::of(5.0, reset)]
            .into_iter()
            .enumerate()
        {
            page.append(slot as u32, sample).unwrap();
        }

        let bytes = disk(&page);
        assert_eq!(bytes[..8], 100f64.to_le_bytes());
        if coarse {
            assert_eq!(bytes.len(), 8 + 4 * 24);
        }
        let loaded = Page::from_disk(kind, &bytes).unwrap();
        assert_eq!((loaded.used(), loaded.counter_anchor()), (4, Some(100.0)));

        for page in [&page, &loaded] {
            let mut cursor = Cursor::new(page, 0, 3);
            let points: Vec<StoragePoint> = std::iter::from_fn(|| cursor.next(page)).collect();
            let counters: Vec<f64> = points.iter().map(|p| p.counter).collect();
            assert_eq!((counters[0], counters[2], counters[3]), (106.0, 12.0, 15.0));
            assert!(points[1].sum.is_nan() && counters[1].is_nan());
            assert!(
                points[1]
                    .flags
                    .contains(SnFlags::RESET.with(SnFlags::HAS_GAP))
            );
            for i in [0, 2, 3] {
                assert!(points[i].flags.contains(SnFlags::COUNTER_VALUE_VALID));
            }
            assert_eq!((points[0].sum, points[0].count), (first.value, first.count));
            assert!(points[0].flags.contains(SnFlags::NEGATIVE_PRESENTATION));

            // a cursor in the middle knows the counter too
            let point = Cursor::new(page, 3, 3).next(page).unwrap();
            assert_eq!(point.counter, 15.0);
        }

        assert!(Page::from_disk(kind, &bytes[..8]).is_none(), "header only");
        assert!(Page::from_disk(kind, &bytes[..bytes.len() - 1]).is_none());

        let mut gaps = Page::new_counter(kind, 3, 7.0);
        gaps.append(0, gap).unwrap();
        assert!(!gaps.is_empty(), "a gap can hold a reset");
    }
}

#[test]
fn a_page_gives_back_what_it_says_it_retains() {
    let samples = [
        Sample::of(-1.23456789, SnFlags::NONE),
        Sample::of(f64::NAN, SnFlags::RESET),
        Sample::of(0.0, SnFlags::NONE),
        Sample {
            min: 1.0,
            max: 9.0,
            count: 3,
            anomaly_count: 2,
            ..Sample::of(12.0, SnFlags::RESET.with(SnFlags::COUNT_UNKNOWN))
        },
    ];
    let unlink = |mut p: StoragePoint| {
        p.counter = f64::NAN;
        p.flags = p
            .flags
            .without(SnFlags::COUNTER_VALUE_VALID)
            .without(SnFlags::COUNTER_INVALID);
        format!("{p:?}")
    };
    for base in [PageType::Array32, PageType::ArrayTier1, PageType::Gorilla32] {
        for kind in [base, base.for_counter(true)] {
            let mut page = Page::new(kind, 4);
            for (slot, sample) in samples.iter().enumerate() {
                page.append(slot as u32, *sample).unwrap();
            }
            let mut cursor = Cursor::new(&page, 0, 1);
            for sample in &samples {
                let point = cursor.next(&page).unwrap();
                assert_eq!(unlink(point), unlink(kind.retained(sample)), "{kind:?}");
            }
        }
    }
}

#[test]
fn a_damaged_counter_record_ends_the_counter() {
    let mut page = Page::new_counter(PageType::ArrayTier1Counter, 4, 0.0);
    for slot in 0..4 {
        page.append(slot, Sample::of(1.0, SnFlags::NOT_ANOMALOUS))
            .unwrap();
    }
    let good = disk(&page);
    let record = 8 + 24;
    for (at, value) in [
        (record + 4, f32::NAN.to_bits()), // the minimum
        (record, (-1.0f32).to_bits()),
        (record + 16, 2),       // more anomalies than samples
        (record + 20, 1 << 26), // a flag that is never stored
    ] {
        let mut bytes = good.clone();
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        let page = Page::from_disk(PageType::ArrayTier1Counter, &bytes).unwrap();
        let mut cursor = Cursor::new(&page, 0, 1);
        assert_eq!(cursor.next(&page).unwrap().counter, 1.0);
        for _ in 1..4 {
            let point = cursor.next(&page).unwrap();
            assert!(point.flags.contains(SnFlags::COUNTER_INVALID));
            assert!(point.counter.is_nan());
        }
        assert!(cursor.next(&page).is_none());
        let after = Cursor::new(&page, 3, 1).next(&page).unwrap();
        assert!(after.flags.contains(SnFlags::COUNTER_INVALID));
    }
}

/// One gorilla buffer as stored: `next`, entries, bits and the data words.
fn gorilla_buffer(next: u64, entries: u32, nbits: u32, words: &[u32]) -> Vec<u8> {
    let mut bytes = vec![0; BUFFER_BYTES];
    bytes[0..8].copy_from_slice(&next.to_le_bytes());
    bytes[8..12].copy_from_slice(&entries.to_le_bytes());
    bytes[12..16].copy_from_slice(&nbits.to_le_bytes());
    for (word, out) in words.iter().zip(bytes[16..].chunks_mut(4)) {
        out.copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

/// C (`pgdc_get_next_point_with_origin`) folds the counter from the start of the page again after a failed read, so
/// every later slot is invalid.
#[test]
fn a_gorilla_record_that_does_not_decode_ends_the_counter() {
    let two = StorageNumber::pack_counter(2.0, SnFlags::NOT_ANOMALOUS).0;
    // the second value asks for 32 bits and one is left; that bit then reads as "same as before"
    let mut bytes = 100f64.to_le_bytes().to_vec();
    bytes.extend(gorilla_buffer(0, 3, 35, &[two, 0b110]));
    let page = Page::from_disk(PageType::Gorilla32Counter, &bytes).unwrap();

    let mut cursor = Cursor::new(&page, 0, 1);
    assert_eq!(cursor.next(&page).unwrap().counter, 102.0);
    assert!(cursor.next(&page).is_none());
    let third = cursor.next(&page).unwrap();
    assert!(third.flags.contains(SnFlags::COUNTER_INVALID));
    assert!(third.sum.is_nan() && third.counter.is_nan());
}

/// C's `gorilla_buffer_patch` refuses a chain whose entries overflow 32 bits.
#[test]
fn gorilla_entry_counts_do_not_wrap() {
    let mut bytes = gorilla_buffer(1, u32::MAX, 32, &[1]);
    bytes.extend(gorilla_buffer(0, 3, 34, &[1, 0b11]));
    assert!(Gorilla::from_bytes(&bytes).is_none());
    assert!(Page::from_disk(PageType::Gorilla32, &bytes).is_none());
}
