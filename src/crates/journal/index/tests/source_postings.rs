//! Source-timestamp postings must describe the same captured ENTRY population
//! as the global entry array.

use journal_common::Seconds;
use journal_core::file::{Compression, JournalFile, JournalFileOptions, JournalWriter, MmapMut};
use journal_core::repository::File;
use journal_index::{FieldName, FileIndexer};
use uuid::Uuid;

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

const SOURCE: &[u8] = b"SOURCE_TIMESTAMP=2000000";

struct Fixture {
    _temp: tempfile::TempDir,
    path: std::path::PathBuf,
    file: File,
    journal: Option<JournalFile<MmapMut>>,
    writer: Option<JournalWriter>,
}

impl Fixture {
    fn new(compact: bool, rows: u64) -> Self {
        Self::with_name(compact, rows, "system.journal")
    }

    /// An archived name with an offline header makes the file stable.
    fn archived(compact: bool, rows: u64) -> Self {
        let name = format!(
            "system@{}-0000000000000001-00000000000f4240.journal",
            Uuid::from_u128(3).simple()
        );
        let fixture = Self::with_name(compact, rows, &name);
        let mut bytes = fixture.bytes();
        bytes[16] = 0;
        std::fs::write(&fixture.path, bytes).unwrap();
        fixture
    }

    fn with_name(compact: bool, rows: u64, name: &str) -> Self {
        Self::with_options(rows, name, |options| options.with_compact(compact))
    }

    fn with_options(
        rows: u64,
        name: &str,
        configure: impl FnOnce(JournalFileOptions) -> JournalFileOptions,
    ) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join(Uuid::from_u128(1).simple().to_string());
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join(name);
        let file = File::from_path(&path).unwrap();
        let mut journal = JournalFile::<MmapMut>::create(
            &file,
            configure(JournalFileOptions::new(
                Uuid::from_u128(1),
                Uuid::from_u128(2),
                Uuid::from_u128(3),
            )),
        )
        .unwrap();
        let writer = JournalWriter::new(&mut journal, 1, Uuid::from_u128(2)).unwrap();
        let mut fixture = Self {
            _temp: temp,
            path,
            file,
            journal: Some(journal),
            writer: Some(writer),
        };
        fixture.append(1..=rows, &[b"MESSAGE=row", SOURCE]);
        fixture
    }

    fn append(&mut self, rows: std::ops::RangeInclusive<u64>, payloads: &[&[u8]]) {
        let journal = self.journal.as_mut().unwrap();
        let writer = self.writer.as_mut().unwrap();
        for index in rows {
            writer
                .add_entry(journal, payloads, index * 1_000_000, index)
                .unwrap();
        }
        journal.sync().unwrap();
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(&self.path).unwrap()
    }

    fn index(&self) -> journal_index::Result<usize> {
        let field = FieldName::new_unchecked("SOURCE_TIMESTAMP".to_owned());
        FileIndexer::default()
            .index(&self.file, Some(&field), &[], Seconds(1))
            .map(|index| index.total_entries())
    }

    fn index_message_bitmap(&self) -> journal_index::Result<usize> {
        let field = FieldName::new_unchecked("MESSAGE".to_owned());
        FileIndexer::default()
            .index(&self.file, None, std::slice::from_ref(&field), Seconds(1))
            .map(|index| index.total_entries())
    }

    fn patch(&self, offset: usize, value: u64) {
        let mut bytes = self.bytes();
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        std::fs::write(&self.path, bytes).unwrap();
    }

    /// Drops the writer so the file can be patched like a closed file.
    fn close(mut self) -> Self {
        self.writer = None;
        self.journal = None;
        self
    }
}

fn find_data(bytes: &[u8], compact: bool, payload: &[u8]) -> usize {
    let payload_start = if compact { 72 } else { 64 };
    let mut data = read_u64(bytes, 88) as usize;
    loop {
        let size = read_u64(bytes, data + 8) as usize;
        if bytes[data] == 1 && &bytes[data + payload_start..data + size] == payload {
            return data;
        }
        data += (size + 7) & !7;
        assert!(data < bytes.len(), "missing DATA");
    }
}

#[test]
fn source_postings_beyond_the_captured_tail_are_ignored() {
    for compact in [false, true] {
        let mut fixture = Fixture::new(compact, 14);
        let captured_tail = read_u64(&fixture.bytes(), 136);
        // Rows published after the reader captured its tail.
        fixture.append(15..=16, &[b"MESSAGE=row", SOURCE]);
        fixture.patch(136, captured_tail);

        assert_eq!(fixture.index().unwrap(), 14, "compact={compact}");
    }
}

/// The inline ENTRY target of the source DATA names the DATA object itself.
fn point_source_inline_at_itself(fixture: &Fixture, compact: bool) {
    let data = find_data(&fixture.bytes(), compact, SOURCE);
    fixture.patch(data + 40, data as u64);
}

#[test]
fn source_posting_outside_the_entry_population_is_dropped() {
    for compact in [false, true] {
        for stable in [false, true] {
            let fixture = if stable {
                Fixture::archived(compact, 14).close()
            } else {
                Fixture::new(compact, 14).close()
            };
            point_source_inline_at_itself(&fixture, compact);
            // Entry 1 falls back to its ENTRY realtime; the bogus posting is gone.
            assert_eq!(
                fixture.index().unwrap(),
                14,
                "compact={compact} stable={stable}"
            );
        }
    }
}

/// The last entry is linked into its DATA arrays but not counted: the live
/// writer's publication window, or a closed file left by an older version of this writer before
/// v0.9.0 after a failed append.
#[test]
fn entry_linked_but_not_counted_is_not_an_error() {
    for compact in [false, true] {
        for stable in [false, true] {
            let fixture = if stable {
                Fixture::archived(compact, 14).close()
            } else {
                Fixture::new(compact, 14).close()
            };
            let n_entries = read_u64(&fixture.bytes(), 152);
            fixture.patch(152, n_entries - 1);

            let label = format!("compact={compact} stable={stable}");
            assert_eq!(fixture.index().unwrap(), 13, "{label}");
            assert_eq!(fixture.index_message_bitmap().unwrap(), 13, "{label}");
        }
    }
}

#[test]
fn entry_with_repeated_source_field_counts_once() {
    for compact in [false, true] {
        let mut fixture = Fixture::new(compact, 3);
        fixture.append(
            4..=4,
            &[b"MESSAGE=row", SOURCE, b"SOURCE_TIMESTAMP=3000000"],
        );
        assert_eq!(fixture.index().unwrap(), 4, "compact={compact}");
    }
}

/// An entry with the source field twice must sit where the query scanner
/// reads it (the lowest DATA offset), or a bounded scan stops early and loses
/// rows. Here the first-written value of A is 3s, so A belongs after B (2s).
#[test]
fn repeated_source_field_uses_the_value_the_scanner_reads() {
    use journal_index::{Anchor, Direction, LogQueryParamsBuilder};

    for compact in [false, true] {
        let mut fixture = Fixture::new(compact, 0);
        fixture.append(
            1..=1,
            &[
                b"MESSAGE=row",
                b"SOURCE_TIMESTAMP=3000000",
                b"SOURCE_TIMESTAMP=1000000",
            ],
        );
        fixture.append(2..=2, &[b"MESSAGE=row", SOURCE]);
        let field = FieldName::new_unchecked("SOURCE_TIMESTAMP".to_owned());
        let index = FileIndexer::default()
            .index(&fixture.file, Some(&field), &[], Seconds(1))
            .unwrap();
        let params = LogQueryParamsBuilder::new(Anchor::Head, Direction::Forward)
            .with_source_timestamp_field(Some(field))
            .with_after(journal_common::Microseconds(2_000_000))
            .with_before(journal_common::Microseconds(3_000_000))
            .with_limit(10)
            .build()
            .unwrap();
        let rows = index.find_log_entries(&fixture.file, &params).unwrap();
        let times: Vec<u64> = rows.iter().map(|row| row.timestamp.0).collect();
        assert_eq!(times, vec![2_000_000], "compact={compact}");
    }
}

/// Finds the item of the first ENTRY object that references `data`.
fn find_entry_item(bytes: &[u8], compact: bool, data: usize) -> usize {
    let item_size = if compact { 4 } else { 16 };
    let mut object = read_u64(bytes, 88) as usize;
    loop {
        let size = read_u64(bytes, object + 8) as usize;
        if bytes[object] == 3 {
            let mut item = object + 64;
            while item < object + size {
                let offset = if compact {
                    u32::from_le_bytes(bytes[item..item + 4].try_into().unwrap()) as usize
                } else {
                    read_u64(bytes, item) as usize
                };
                if offset == data {
                    return item;
                }
                item += item_size;
            }
        }
        object += (size + 7) & !7;
        assert!(object < bytes.len(), "missing ENTRY item");
    }
}

fn source_query_times(fixture: &Fixture, after: u64, before: u64) -> Vec<u64> {
    use journal_index::{Anchor, Direction, LogQueryParamsBuilder};

    let field = FieldName::new_unchecked("SOURCE_TIMESTAMP".to_owned());
    let index = FileIndexer::default()
        .index(&fixture.file, Some(&field), &[], Seconds(1))
        .unwrap();
    let params = LogQueryParamsBuilder::new(Anchor::Head, Direction::Forward)
        .with_source_timestamp_field(Some(field))
        .with_after(journal_common::Microseconds(after))
        .with_before(journal_common::Microseconds(before))
        .with_limit(10)
        .build()
        .unwrap();
    let rows = index.find_log_entries(&fixture.file, &params).unwrap();
    rows.iter().map(|row| row.timestamp.0).collect()
}

/// journald's flush (`journal_file_copy_entry`) keeps the source entry's item
/// order, so a repeated field's first item need not have the lowest DATA
/// offset. The index must still use the value the scanner reads first.
#[test]
fn repeated_source_field_follows_unsorted_entry_items() {
    for compact in [false, true] {
        let mut fixture = Fixture::new(compact, 0);
        fixture.append(
            1..=1,
            &[
                b"MESSAGE=row",
                b"SOURCE_TIMESTAMP=3000000",
                b"SOURCE_TIMESTAMP=1000000",
            ],
        );
        fixture.append(2..=2, &[b"MESSAGE=row", SOURCE]);
        let fixture = fixture.close();

        // Swap the two source items, so the higher DATA offset comes first.
        let mut bytes = fixture.bytes();
        let late = find_data(&bytes, compact, b"SOURCE_TIMESTAMP=3000000");
        let early = find_data(&bytes, compact, b"SOURCE_TIMESTAMP=1000000");
        let first = find_entry_item(&bytes, compact, late);
        let second = find_entry_item(&bytes, compact, early);
        let item_size = if compact { 4 } else { 16 };
        let saved = bytes[first..first + item_size].to_vec();
        bytes.copy_within(second..second + item_size, first);
        bytes[second..second + item_size].copy_from_slice(&saved);
        std::fs::write(&fixture.path, bytes).unwrap();

        assert_eq!(
            source_query_times(&fixture, 0, 2_500_000),
            vec![1_000_000, 2_000_000],
            "compact={compact}"
        );
    }
}

/// The scanner decompresses source timestamps, so the index must too.
#[test]
fn compressed_source_timestamp_is_indexed_by_its_value() {
    let padded = format!("SOURCE_TIMESTAMP={}3000000", "0".repeat(600));
    for compression in [Compression::Zstd, Compression::Lz4, Compression::Xz] {
        // The writer compresses payloads of 512 bytes or more.
        let mut fixture = Fixture::with_options(0, "system.journal", |options| {
            options.with_compression(compression)
        });
        // Row 1 (realtime 1s) has source 4s; row 5 (realtime 5s) has the
        // compressed source 3s. Indexed by its realtime instead, row 5 would
        // sort after row 1 and the scan would stop at 4s before reaching it.
        fixture.append(1..=1, &[b"MESSAGE=row", b"SOURCE_TIMESTAMP=4000000"]);
        fixture.append(5..=5, &[b"MESSAGE=row", padded.as_bytes()]);
        let fixture = fixture.close();
        let bytes = fixture.bytes();
        assert!(
            !bytes
                .windows(padded.len())
                .any(|window| window == padded.as_bytes()),
            "{compression:?}: the padded source timestamp was stored uncompressed"
        );

        assert_eq!(
            source_query_times(&fixture, 2_500_000, 3_500_000),
            vec![3_000_000],
            "{compression:?}"
        );
    }
}
