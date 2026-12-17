//! A file read on demand ([`chunk_file::Image`]) answers every accessor
//! exactly as the same bytes in memory do, failures included: each fixture
//! is opened both ways, clean and corrupted (a flipped bit in the table of
//! contents, in each chunk, inside the frames of a framed chunk; the file
//! truncated), and the two transcripts of every public accessor are
//! compared.

use std::fmt::Write as _;
use std::io::Write as _;

use bumpalo::Bump;

use crate::{FieldTier, Filter, Grid, IndexReader, IndexWriter, MetaReader, RowIndex};

/// A logs file with low, mid and high-card fields over a few thousand rows,
/// its primary chunk and its high-card dictionaries framed in small pieces,
/// so most of it lies past the image's front.
fn logs_file() -> Vec<u8> {
    let arena = Bump::new();
    let mut ri = RowIndex::new(&arena, 64);
    for i in 0..3000usize {
        let kvs = [
            format!("level={}", ["info", "warn", "error"][i % 3]),
            format!("host=h{:03}", (i * 7) % 150),
            format!("request=r{:06}", (i * 7919) % 2999),
            format!("body=message number {i} from {}", i % 11),
        ];
        let tokens: Vec<_> = kvs.iter().map(|kv| ri.intern(None, kv)).collect();
        ri.row(1_000_000_000_000 + i as i64 * 1_000_000, &tokens);
    }
    crate::high_index::with_block_key_bytes(512, || {
        crate::primary_index::with_group_value_bytes(256, || {
            let (buf, _, _) =
                IndexWriter::write_into(&ri, std::io::Cursor::new(Vec::new()), Vec::new()).unwrap();
            buf.into_inner()
        })
    })
}

/// Every fixture: the logs file above, the query suite's files in both
/// layouts, and a traces file.
fn fixtures() -> Vec<(String, Vec<u8>)> {
    let mut out = vec![("logs".to_string(), logs_file())];
    type Build = fn() -> Vec<u8>;
    let builders: [(&str, Build); 4] = [
        ("query", super::query::query_fixture),
        ("multivalued", super::query::multivalued_fixture),
        ("complemented", super::query::complemented_fixture),
        ("tiered", super::query::tiered_fixture),
    ];
    for (name, build) in builders {
        let [whole, framed] = super::query::both_layouts(build);
        out.push((format!("{name}/whole"), whole));
        out.push((format!("{name}/framed"), framed));
    }
    let rows: Vec<_> = (1..=40u8)
        .map(|i| {
            (
                crate::index_reader::tests::sid(i),
                crate::index_reader::tests::sid(i / 2),
            )
        })
        .collect();
    out.push((
        "traces".to_string(),
        crate::index_reader::tests::trace_file(&rows),
    ));
    out
}

/// What every public accessor returns for `data`, as text.
fn transcript(data: chunk_file::Bytes<'_>) -> String {
    let mut t = String::new();
    let raw = crate::reader::ChunkReader::open_bytes(data);
    match &raw {
        Err(e) => writeln!(t, "chunk reader: {e}").unwrap(),
        Ok(raw) => {
            writeln!(t, "summary: {:?}", raw.summary().map(|s| s.record_count)).unwrap();
            for id in [crate::CHUNK_SUMMARY, crate::CHUNK_META, crate::CHUNK_TIMS] {
                writeln!(t, "raw {:?}: {:?}", id, raw_chunk(raw, id)).unwrap();
            }
            writeln!(
                t,
                "primary raw: {:?}",
                raw.primary_raw().map(<[u8]>::to_vec)
            )
            .unwrap();
            writeln!(
                t,
                "primary index raw: {:?}",
                raw.primary_index_raw().map(<[u8]>::to_vec)
            )
            .unwrap();
            for i in 0..4u16 {
                writeln!(t, "mid {i}: {:?}", raw.mid_field_raw(i).map(<[u8]>::to_vec)).unwrap();
                writeln!(
                    t,
                    "high {i}: {:?}",
                    raw.high_field_raw(i).map(<[u8]>::to_vec)
                )
                .unwrap();
                writeln!(
                    t,
                    "high index {i}: {:?}",
                    raw.high_field_index_raw(i).map(<[u8]>::to_vec)
                )
                .unwrap();
                match raw.high_field_dict(i) {
                    Err(e) => writeln!(t, "high dict {i}: {e}").unwrap(),
                    Ok(None) => writeln!(t, "high dict {i}: none").unwrap(),
                    Ok(Some(dict)) => {
                        let mut keys = Vec::new();
                        let walked = dict.for_each_block(|first, blob, offsets, masks| {
                            for (i, &mask) in masks.iter().enumerate() {
                                let key = &blob[offsets[i] as usize..offsets[i + 1] as usize];
                                keys.push((first + i as u32, key.to_vec(), mask));
                            }
                        });
                        writeln!(t, "high dict {i}: {walked:?} {keys:?}").unwrap();
                    }
                }
            }
            for b in 0..4u8 {
                writeln!(
                    t,
                    "batch {b}: {:?}",
                    raw.stream_batch_raw(b).map(<[u8]>::to_vec)
                )
                .unwrap();
            }
        }
    }

    match MetaReader::open_bytes(data) {
        Err(e) => writeln!(t, "meta reader: {e}").unwrap(),
        Ok(meta) => {
            writeln!(t, "meta metadata: {:?}", meta.metadata()).unwrap();
            if let Ok(fields) = meta.field_table() {
                for field in fields.iter() {
                    let mut values = Vec::new();
                    let listed = meta.for_each_field_value(&field.name, |v| {
                        values.push(v.to_vec());
                        std::ops::ControlFlow::Continue(())
                    });
                    writeln!(t, "values {}: {listed:?} {values:?}", field.name).unwrap();
                }
            }
            writeln!(t, "rollup: {:?}", meta.trace_rollup()).unwrap();
        }
    }

    let reader = match IndexReader::open_bytes(data) {
        Ok(reader) => reader,
        Err(e) => {
            writeln!(t, "index reader: {e}").unwrap();
            return t;
        }
    };
    writeln!(t, "fields: {:?}", reader.field_table()).unwrap();
    writeln!(t, "metadata: {:?}", reader.metadata()).unwrap();
    let mut primary = Vec::new();
    let walked =
        reader.primary_for_each(|key, value| primary.push((key.to_vec(), format!("{value:?}"))));
    writeln!(t, "primary: {walked:?} {primary:?}").unwrap();
    for (key, _) in &primary {
        writeln!(
            t,
            "lookup: {:?}",
            reader.primary_lookup(key).map(|v| format!("{v:?}"))
        )
        .unwrap();
    }
    writeln!(
        t,
        "timestamps: {:?}",
        reader.load_timestamps().map(|ts| ts.len())
    )
    .unwrap();
    writeln!(t, "entries: {:?}", reader.load_all_stream_entries()).unwrap();
    writeln!(t, "trace ids: {:?}", reader.trace_ids()).unwrap();
    writeln!(t, "span ids: {:?}", reader.span_ids()).unwrap();
    writeln!(t, "parent span ids: {:?}", reader.parent_span_ids()).unwrap();
    writeln!(t, "trace id index: {:?}", reader.trace_id_index()).unwrap();

    let names: Vec<String> = reader
        .field_table()
        .iter()
        .map(|f| f.name.clone())
        .collect();
    let low: Vec<&str> = reader
        .field_table()
        .iter()
        .filter(|f| f.tier != FieldTier::High)
        .map(|f| f.name.as_str())
        .collect();
    let positions: Vec<u32> = (0..reader.total_logs()).collect();
    writeln!(t, "rows: {:?}", reader.materialize_rows(&positions)).unwrap();
    for name in &names {
        writeln!(t, "field {name}: {:?}", reader.field_values(name)).unwrap();
    }

    let window = i64::MIN..i64::MAX;
    let grid = Grid {
        bucket_start_ns: 999_000_000_000,
        bucket_width_ns: 500_000_000,
        num_buckets: 16,
    };
    let mut filters = vec![(Filter::new(), None)];
    for (key, _) in primary.iter().step_by(3) {
        let key = String::from_utf8_lossy(key);
        if let Some((field, value)) = key.split_once('=') {
            filters.push((Filter::new().select(field, value), None));
        }
    }
    for name in &names {
        filters.push((Filter::new().select(name.as_str(), "v1"), None));
        filters.push((Filter::new().select_pattern(name.as_str(), "1"), None));
    }
    filters.push((Filter::new(), Some("number 12")));
    filters.push((Filter::new(), Some("absent")));
    for (filter, query) in &filters {
        let chunks = crate::DecodedChunks::new();
        let file = reader.with_chunks(&chunks);
        let compiled = match file.compile_filter(filter, *query) {
            Ok(compiled) => compiled,
            Err(e) => {
                writeln!(t, "compile {filter:?} {query:?}: {e}").unwrap();
                continue;
            }
        };
        writeln!(
            t,
            "count: {:?}",
            file.matched_count(&compiled, window.clone())
        )
        .unwrap();
        let matched = file.matched_positions(&compiled, window.clone());
        writeln!(t, "positions: {matched:?}").unwrap();
        writeln!(
            t,
            "facets: {:?}",
            file.facets(&low, &compiled, window.clone())
        )
        .unwrap();
        for name in &names {
            writeln!(
                t,
                "timeline {name}: {:?}",
                file.timeline(name, &compiled, grid)
            )
            .unwrap();
        }
        if let Ok(matched) = matched {
            writeln!(t, "matched rows: {:?}", file.materialize_rows(&matched)).unwrap();
        }
    }
    t
}

fn raw_chunk(
    raw: &crate::reader::ChunkReader<'_>,
    id: chunk_file::ChunkId,
) -> Result<Vec<u8>, String> {
    match id {
        crate::CHUNK_SUMMARY => raw.summary_raw(),
        crate::CHUNK_META => raw.metadata_raw(),
        _ => raw.timestamps_raw(),
    }
    .map(<[u8]>::to_vec)
    .map_err(|e| e.to_string())
}

/// The transcript of `bytes` held in memory and read from a file.
fn both_ways(bytes: &[u8]) -> (String, String) {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(bytes).unwrap();
    let image = chunk_file::Image::read(&file).unwrap();
    (
        transcript(chunk_file::Bytes::Slice(bytes)),
        transcript(chunk_file::Bytes::from(&image)),
    )
}

fn assert_same(name: &str, bytes: &[u8]) {
    let (slice, image) = both_ways(bytes);
    let mut differs = None;
    for (a, b) in slice.lines().zip(image.lines()) {
        if a != b && !same_failure_of_materialize(a, b) {
            differs = Some((a.to_string(), b.to_string()));
            break;
        }
    }
    assert_eq!(slice.lines().count(), image.lines().count(), "{name}");
    assert!(
        differs.is_none(),
        "{name}: the image answers differently: {differs:?}"
    );
}

/// Materializing rows of a file with several damaged high-card fields
/// reports whichever field it resolves first, and it resolves them in hash
/// order (`KvResolver`), so two runs over the same bytes may name different
/// fields. Both must fail.
fn same_failure_of_materialize(a: &str, b: &str) -> bool {
    ["rows: Err(", "matched rows: Err("]
        .iter()
        .any(|prefix| a.starts_with(prefix) && b.starts_with(prefix))
}

#[test]
fn every_fixture_reads_the_same_from_a_file() {
    let fixtures = fixtures();
    let (logs, _) = both_ways(&fixtures[0].1);
    // The logs fixture exercises what the image must get right: reads past
    // the front, a framed primary chunk and framed dictionaries, and rows.
    assert!(fixtures[0].1.len() > 4 * chunk_file::bytes::FRONT_BYTES);
    assert!(logs.contains("primary index raw: Ok"));
    assert!(logs.contains("high dict 0: Ok(())"));
    for (name, bytes) in &fixtures {
        assert_same(name, bytes);
    }
}

#[test]
fn corrupted_fixtures_fail_the_same_from_a_file() {
    for (name, clean) in fixtures() {
        let container =
            chunk_file::container::Container::open(&clean, crate::MAGIC, crate::VERSION).unwrap();
        let num_chunks = u32::from_le_bytes(clean[8..12].try_into().unwrap()) as usize;
        let toc_end = chunk_file::container::HEADER_SIZE + chunk_file::Toc::byte_size(num_chunks);

        // Every byte of the header and the TOC, one bit each.
        for at in 0..toc_end {
            let mut bytes = clean.clone();
            bytes[at] ^= 1 << (at % 8);
            assert_same(&format!("{name}: toc byte {at}"), &bytes);
        }

        // In each chunk: its first, middle and last payload bytes and its
        // crc32. For a framed chunk the middle byte lies inside a frame.
        let toc = chunk_file::Toc::parse(
            &clean,
            chunk_file::container::HEADER_SIZE,
            num_chunks as u32,
        )
        .unwrap();
        for meta in toc.iter() {
            assert!(container.has_chunk(meta.id));
            let (start, end) = (meta.offset as usize, (meta.offset + meta.size) as usize);
            for at in [start, start + (end - start) / 2, end - 5, end - 1] {
                let mut bytes = clean.clone();
                bytes[at] ^= 0x10;
                assert_same(&format!("{name}: chunk {:?} byte {at}", meta.id), &bytes);
            }
            // Inside each quarter of a long chunk, to land in several frames.
            if end - start > 64 {
                for q in 1..4 {
                    let at = start + (end - start) * q / 4 + 3;
                    let mut bytes = clean.clone();
                    bytes[at] ^= 0x01;
                    assert_same(&format!("{name}: chunk {:?} byte {at}", meta.id), &bytes);
                }
            }
            // Truncated inside the chunk and right before it.
            assert_same(&format!("{name}: cut at {start}"), &clean[..start]);
            assert_same(
                &format!("{name}: cut in {:?}", meta.id),
                &clean[..start + (end - start) / 2],
            );
        }
        for len in [0, 11, 12, toc_end - 1, clean.len() - 1] {
            assert_same(&format!("{name}: cut at {len}"), &clean[..len]);
        }
    }
}

/// A file that shrinks under an open image fails the read that comes back
/// short, and only that read.
#[test]
fn a_file_shrunk_under_its_image_fails_the_short_read() {
    let clean = logs_file();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&clean).unwrap();
    let image = chunk_file::Image::read(&file).unwrap();
    let reader = IndexReader::open_bytes(chunk_file::Bytes::from(&image)).unwrap();
    file.set_len(clean.len() as u64 / 2).unwrap();
    let positions: Vec<u32> = (0..reader.total_logs()).collect();
    match reader.materialize_rows(&positions) {
        Err(crate::Error::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof),
        other => panic!("expected a short read, got {other:?}"),
    }
}
