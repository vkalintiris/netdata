// SPDX-License-Identifier: GPL-3.0-or-later
use std::fs;

use nd_base::SnFlags;
use nd_dbengine::Uuid;
use nd_dbengine::format::extent::{BuildError, DecodedExtent, ExtentError, StoredPage};
use nd_dbengine::format::files::{create_pair, write_journal_v2};
use nd_dbengine::format::index::{IndexBuilder, IndexPage};
use nd_dbengine::format::journal_v1::Transaction;
use nd_dbengine::format::validate::validate;
use nd_dbengine::format::{
    Compression, Extent, Extents, FileKind, JournalV2, PageDescriptor, TierDir,
};
use nd_dbengine::page::{Cursor, Page, PageType, Sample};
use nd_test::Random;

use crate::fixtures::*;
use crate::support::page_bytes;

fn page(kind: PageType, n: u16) -> Page {
    let mut page = Page::new(kind, n);
    for slot in 0..n {
        let sample = Sample::of(f64::from(slot / 10), SnFlags::NOT_ANOMALOUS);
        page.append(u32::from(slot), sample).unwrap();
    }
    page
}

fn stored(uuid: u8, page: &Page) -> StoredPage<'_> {
    StoredPage {
        uuid: [uuid; 16],
        start_time_ut: FIRST as u64 * 1_000_000,
        end_time_ut: (FIRST as u64 + u64::from(page.used()) - 1) * 1_000_000,
        update_every_s: 1,
        page,
    }
}

#[test]
fn what_is_written_is_recovered_with_each_page_type_and_compression() {
    let temp = tempfile::tempdir().unwrap();
    let dir = TierDir::new(temp.path(), true);
    let pages = [
        page(PageType::Gorilla32, 1000),
        page(PageType::Array32, 1000),
        page(PageType::ArrayTier1, 100),
        page(PageType::Gorilla32Counter, 1000),
        page(PageType::Array32Counter, 1000),
        page(PageType::ArrayTier1Counter, 100),
    ];
    let mut id = 1;
    for fileno in 1..=2 {
        let (mut data, mut journal) = create_pair(&dir, fileno).unwrap();
        for (i, compression) in [Compression::Zstd, Compression::Lz4, Compression::None]
            .into_iter()
            .cycle()
            .take(pages.len())
            .enumerate()
        {
            let uuid = (fileno * 10) as u8 + i as u8;
            let extent = Extent::build(&[stored(uuid, &pages[i])], compression).unwrap();
            let offset = data.append(&[&extent], &mut || ()).unwrap()[0];
            journal
                .append(
                    &[Transaction {
                        id,
                        extent_offset: offset,
                        extent_size: extent.bytes().len() as u32,
                        descriptors: extent.descriptors().to_vec(),
                    }],
                    &mut || (),
                )
                .unwrap();
            id += 1;

            let read = Extents::open(&dir, fileno)
                .and_then(|data| data.read(offset, extent.bytes().len() as u32))
                .unwrap();
            assert_eq!(read, extent.bytes());
            let decoded = DecodedExtent::decode(&read).unwrap();
            assert_eq!(decoded.compression(), compression);
            let loaded = decoded.load_page(0, 1, NOW).unwrap().page.unwrap();
            assert_eq!(loaded.used(), pages[i].used());
        }
        assert_eq!(journal.position(), 7 * 4096);
    }

    let (state, table) = run(&dir, 0);
    assert_eq!(state.next_transaction_id, 13);
    assert_eq!(table.0.len(), 12);
    assert!(state.datafiles[0].is_sealed());
    assert_eq!(state.datafiles[0].samples, 4200);
    assert_eq!(state.datafiles[1].open_pages.len(), 6);
}

#[test]
fn compression_is_dropped_when_it_does_not_help() {
    let mut noise = Page::new(PageType::Array32, 1);
    noise.append(0, Sample::of(1.0, SnFlags::NONE)).unwrap();
    for compression in [Compression::Zstd, Compression::Lz4] {
        let extent = Extent::build(&[stored(1, &noise)], compression).unwrap();
        assert_eq!(extent.bytes()[4], Compression::None as u8);
        assert_eq!(extent.padded_len(), 4096);
    }
}

#[test]
fn an_extent_without_samples_is_not_built() {
    assert_eq!(
        Extent::build(&[], Compression::Zstd).unwrap_err(),
        BuildError::PageCount(0)
    );
    let empty = Page::new(PageType::Array32, 1);
    assert_eq!(
        Extent::build(&[stored(1, &empty)], Compression::Zstd).unwrap_err(),
        BuildError::EmptyPage(0)
    );
}

fn indexed(uuid: u8, start: i64, end: i64, offset: u64) -> IndexPage {
    IndexPage {
        uuid: [uuid; 16],
        start_time_s: start,
        end_time_s: end,
        update_every_s: 1,
        extent_offset: offset,
        extent_size: 100,
    }
}

#[test]
fn an_index_keeps_one_page_per_start_time() {
    let mut builder = IndexBuilder::new();
    builder.add(indexed(2, 100, 110, 8192));
    builder.add(indexed(1, 100, 105, 12288));
    // later end wins, and empties the extent at 12288
    builder.add(indexed(1, 100, 120, 16384));
    // same end: the earlier extent wins
    builder.add(indexed(2, 100, 110, 4096));
    // shorter: ignored
    builder.add(indexed(2, 100, 101, 20480));
    let index = builder.finish().unwrap();
    assert_eq!(
        (
            index.extent_count(),
            index.metric_count(),
            index.page_count()
        ),
        (2, 2, 2)
    );

    let journal = JournalV2::parse(index.encode(4096).unwrap().bytes, 4096, true).unwrap();
    let offsets: Vec<_> = (0..2)
        .map(|i| journal.extent(i).unwrap().datafile_offset)
        .collect();
    assert_eq!(offsets, [4096, 16384]);
    let found = journal.find_pages(&[1; 16], 0, i64::MAX);
    assert_eq!((found[0].end_time_s, found[0].extent_offset), (120, 16384));
    assert_eq!(journal.total_samples(), (21 + 11, false));
    assert!(IndexBuilder::new().finish().is_none());
}

#[test]
fn an_index_of_many_pages_has_the_size_that_c_gives_it() {
    let temp = tempfile::tempdir().unwrap();
    let dir = TierDir::new(temp.path(), false);
    let mut builder = IndexBuilder::new();
    for metric in 0..50u8 {
        for n in 0..20 {
            builder.add(indexed(
                metric,
                1000 + n * 10,
                1009 + n * 10,
                4096 * (n as u64 + 1),
            ));
        }
    }
    let encoded = builder.finish().unwrap().encode(4096 * 21).unwrap();
    // C reserves a page header and trailer for every page and writes them per metric
    assert_eq!(
        encoded.bytes.len(),
        4096 + 20 * 16 + 4 + 50 * 36 + 4 + 1000 * 52 + 50 * 4 + 4 + 4
    );
    write_journal_v2(&dir, 1, &encoded.bytes, &mut || ()).unwrap();
    let bytes = fs::read(dir.file(FileKind::JournalV2, 1)).unwrap();
    let journal = JournalV2::parse(bytes, 4096 * 21, true).unwrap();
    assert_eq!(journal.find_pages(&[49; 16], 1015, 1032).len(), 3);
}

/// Values C's `validate_page` (pdc.c) gave when compiled on its own.
#[test]
fn validation_matches_c() {
    const START: u64 = 1_700_000_000;
    const NOW: i64 = 1_800_000_000;
    let counted = PageDescriptor::counted_tail;
    let end = |seconds: u64| (START + seconds) * 1_000_000;
    let cases = [
        (2, 512, counted(61, 60), 0, NOW, Some((60, 1, 61))),
        (2, 512, counted(100, 60), 1, NOW, None),
        (0, 400, end(50), 1, NOW, None),
        (0, 400, end(200), 2, NOW, Some((198, 2, 100))),
        (0, 4, end(0), 5, NOW, Some((0, 5, 1))),
        (0, 400, end(99), 0, START as i64 + 50, None),
        (1, 4096, end(255), 0, 0, Some((255, 1, 256))),
        (2, 5120, counted(1024, 1023), 0, 0, Some((1023, 1, 1024))),
        (2, 5121, counted(1024, 1023), 0, 0, None),
        (0, 4100, end(100), 1, 0, None),
        // sjr-health (5e09cda807) refuses a gorilla page without entries or with part of a buffer
        (2, 512, counted(0, 10), 3, 0, None),
        (2, 700, counted(61, 60), 0, NOW, None),
        // counter pages: the frequency is stored, that of the metric does not matter, and nothing is repaired
        (3, 8 + 4, counted(1, 60), 0, NOW, Some((0, 60, 1))),
        (3, 8 + 3 * 4, counted(3, 60), 1, NOW, Some((120, 60, 3))),
        (4, 8 + 3 * 24, counted(3, 60), 1, NOW, Some((120, 60, 3))),
        (5, 8 + 512, counted(3, 60), 1, NOW, Some((120, 60, 3))),
        (5, 8 + 5120, counted(1024, 1), 1, NOW, Some((1023, 1, 1024))),
        (5, 8 + 5121, counted(1024, 1), 1, NOW, None),
        (3, 8 + 3 * 4, counted(4, 60), 1, NOW, None),
        (4, 8 + 3 * 24 - 1, counted(3, 60), 1, NOW, None),
        (3, 8 + 3 * 4, counted(3, 0), 1, NOW, None),
        (3, 8, counted(0, 60), 1, NOW, None),
        (3, 7, counted(1, 60), 1, NOW, None),
        (3, 8 + 3 * 4, counted(3, 60), 1, START as i64 + 119, None),
        (5, 8 + 512, counted(u32::MAX, u32::MAX), 1, NOW, None),
        (6, 512, counted(3, 60), 1, 0, None),
        // shorter than one point
        (0, 3, end(100), 10, NOW, None),
        (1, 15, end(100), 10, NOW, None),
        // where `usize` has 32 bits, this many entries of 4 bytes come round to 4 bytes
        (3, 8 + 4, counted((1 << 30) + 1, 1), 1, 0, None),
    ];
    for (i, (page_type, page_length, tail, known, now, expected)) in cases.into_iter().enumerate() {
        let descriptor = PageDescriptor {
            page_type,
            uuid: Uuid::default(),
            page_length,
            start_time_ut: START * 1_000_000,
            tail,
        };
        let got = validate(&descriptor, known, now)
            .map(|v| (v.end_time_s - v.start_time_s, v.update_every_s, v.entries));
        assert_eq!(got, expected, "case {i}");
    }
}

/// Damages bytes and repairs the checksum that covers them, so that the parsers look further. `check` says whether it has
/// read something all the same, and some of these must be.
fn mutations(original: &[u8], from: usize, crc_at: usize, mut check: impl FnMut(&[u8]) -> bool) {
    let mut random = Random::new(1);
    let mut accepted = 0;
    for _ in 0..3000 {
        let mut bytes = original.to_vec();
        for _ in 0..3 {
            let at = random.of(from as u64..crc_at as u64) as usize;
            bytes[at] = match random.of(0..3) {
                0 => 0xff,
                1 => 0,
                _ => random.number() as u8,
            };
        }
        let crc = crc32fast::hash(&bytes[from..crc_at]);
        bytes[crc_at..crc_at + 4].copy_from_slice(&crc.to_le_bytes());
        accepted += usize::from(check(&bytes));
    }
    assert!(accepted > 100, "{accepted}");
}

#[test]
fn a_damaged_extent_is_refused_or_read_without_a_panic() {
    let gorilla = page(PageType::Gorilla32, 1000);
    let counter = page(PageType::Gorilla32Counter, 1000);
    let rollup = page(PageType::ArrayTier1Counter, 100);
    let extent = Extent::build(
        &[stored(1, &gorilla), stored(2, &counter), stored(3, &rollup)],
        Compression::None,
    )
    .unwrap();
    let end = extent.bytes().len() - 4;
    mutations(extent.bytes(), 0, end, |bytes| {
        let Ok(decoded) = DecodedExtent::decode(bytes) else {
            return false;
        };
        let mut pages = 0;
        for i in 0..decoded.descriptors().len() {
            if let Some(page) = decoded.load_page(i, 1, NOW).and_then(|l| l.page) {
                let mut cursor = Cursor::new(&page, 3, 1);
                while cursor.next(&page).is_some() {}
                pages += 1;
            }
        }
        pages > 0
    });
    let mut flipped = extent.bytes().to_vec();
    flipped[10] ^= 1;
    assert_eq!(
        DecodedExtent::decode(&flipped).unwrap_err(),
        ExtentError::Checksum
    );
    assert_eq!(
        DecodedExtent::decode(&flipped[..40]).unwrap_err(),
        ExtentError::Size(40)
    );
}

#[test]
fn a_damaged_journal_is_replayed_without_a_panic() {
    let journal = fixture("gorilla-tier0", FileKind::Journal);
    let record =
        4096 + 15 + usize::from(u16::from_le_bytes(journal[4109..4111].try_into().unwrap()));
    mutations(&journal, 4096, record, |bytes| {
        let (transactions, _) = replay(bytes);
        for descriptor in transactions.iter().flat_map(|t| &t.descriptors) {
            let _ = validate(descriptor, 1, NOW);
        }
        !transactions.is_empty()
    });
}

#[test]
fn a_damaged_index_is_refused_or_read_without_a_panic() {
    let original = fixture("gorilla-tier0", FileKind::JournalV2);
    let walk = |bytes: &[u8]| {
        let _ = JournalV2::parse(bytes, 0, true);
        let Ok(journal) = JournalV2::parse(bytes, 0, false) else {
            return false;
        };
        for metric in journal.metrics().take(100) {
            let _ = journal.find_pages(&metric.uuid, 0, i64::MAX);
            if let Some(pages) = journal.pages(&metric) {
                pages.for_each(drop);
            }
        }
        let _ = (
            journal.metric_list_is_intact(),
            journal.samples(),
            journal.total_samples(),
        );
        true
    };
    // the header, repairing the file trailer
    let trailer = original.len() - 4;
    let mut random = Random::new(7);
    let mut accepted = 0;
    for _ in 0..3000 {
        let mut bytes = original.clone();
        for _ in 0..3 {
            let at = random.of(4..60) as usize;
            // small numbers are more often in their bounds
            bytes[at] = random.number() as u8 >> random.of(0..8);
        }
        let crc = crc32fast::hash(&bytes[..72]);
        bytes[trailer..].copy_from_slice(&crc.to_le_bytes());
        accepted += usize::from(walk(&bytes));
    }
    assert!(accepted > 0);
    // everything else
    accepted = 0;
    for at in 0..original.len() {
        let mut bytes = original.clone();
        bytes[at] ^= 0xff;
        accepted += usize::from(walk(&bytes));
    }
    assert!(accepted > 0);
}

/// An extent whose checksum holds but whose payload does not uncompress: C logs it and serves no page.
#[test]
fn a_payload_that_does_not_uncompress_gives_no_page() {
    let gorilla = page(PageType::Gorilla32, 1000);
    for compression in [Compression::Zstd, Compression::Lz4] {
        let extent = Extent::build(&[stored(1, &gorilla)], compression).unwrap();
        let mut bytes = extent.bytes().to_vec();
        assert!(!DecodedExtent::decode(&bytes).unwrap().is_damaged());
        let end = bytes.len() - 4;
        bytes[6 + 37..end].fill(0xff);
        let crc = crc32fast::hash(&bytes[..end]);
        bytes[end..].copy_from_slice(&crc.to_le_bytes());

        let decoded = DecodedExtent::decode(&bytes).unwrap();
        assert!(decoded.is_damaged());
        let loaded = decoded.load_page(0, 1, NOW).unwrap();
        assert!(loaded.valid.is_none() && loaded.page.is_none());
    }
}

/// The end time bound is the clock plus one second (C: `max_acceptable_collected_time`).
#[test]
fn an_extent_page_ending_a_second_ahead_loads() {
    let array = page(PageType::Array32, 10);
    let extent = Extent::build(&[stored(1, &array)], Compression::None).unwrap();
    let decoded = DecodedExtent::decode(extent.bytes()).unwrap();
    let loads = |now| decoded.load_page(0, 1, now).unwrap().valid.is_some();
    assert!(loads(FIRST + 8));
    assert!(!loads(FIRST + 7));
}

/// C (`epdl_populate_pages_from_extent_data`) takes no page of an extent whose payload does not uncompress to the sum
/// of the page lengths.
#[test]
fn a_payload_that_uncompresses_short_is_damaged() {
    let mut page = Page::new_counter(PageType::Array32Counter, 4, 100.0);
    for slot in 0..4 {
        page.append(slot, Sample::of(5.0, SnFlags::NOT_ANOMALOUS))
            .unwrap();
    }
    let payload = page_bytes(&page);
    assert_eq!(payload.len(), 24);
    let start_time_ut = (NOW as u64 - 10) * 1_000_000;
    let descriptor = PageDescriptor {
        page_type: PageType::Array32Counter as u8,
        uuid: [1; 16],
        page_length: 24,
        start_time_ut,
        tail: PageDescriptor::counted_tail(4, 1),
    };

    for (compression, stored) in [
        (2, zstd::bulk::compress(&payload[..12], 3).unwrap()),
        (1, lz4_flex::block::compress(&payload[..12])),
    ] {
        let mut bytes = (stored.len() as u32).to_le_bytes().to_vec();
        bytes.extend([compression, 1, descriptor.page_type]);
        bytes.extend(descriptor.uuid);
        bytes.extend(descriptor.page_length.to_le_bytes());
        bytes.extend(descriptor.start_time_ut.to_le_bytes());
        bytes.extend(descriptor.tail.to_le_bytes());
        bytes.extend(&stored);
        bytes.extend(crc32fast::hash(&bytes).to_le_bytes());

        let extent = DecodedExtent::decode(&bytes).unwrap();
        assert!(extent.is_damaged(), "{compression}");
        let loaded = extent.load_page(0, 1, NOW).unwrap();
        assert!(loaded.valid.is_none() && loaded.page.is_none());
    }
}
