//! Tests for the framed primary chunk and its index.
//!
//! Pins:
//!
//! - a framed payload decodes, whole, to exactly the bincode of the map
//!   (what every existing reader sees), and a chunk too small to frame
//!   packs exactly as before, with no index;
//! - groups are cut at field boundaries, greedily by value bytes;
//! - the framed reader agrees with the whole decode on generated chunks
//!   (one field, many small fields, one large field among small ones, a
//!   field name that extends another with a dot), probing the first and
//!   last value of every group, and decodes only the groups it is asked
//!   for;
//! - every validation of the index and of a decoded group returns
//!   `CorruptIndex`, as does a `PRIX` without its `PRIM`; a flipped byte in
//!   one group's frame fails that group's lookups only, and the whole path
//!   catches it by the chunk's crc32;
//! - files written through the writers carry `PRIX` right before a large
//!   `PRIM`, so `PRIM` still closes the hot prefix, and the declaration is
//!   enforced both ways.

use std::io::Cursor;

use bumpalo::Bump;

use super::*;
use crate::reader::ChunkReader;
use crate::{IndexWriter, RowIndex, ZSTD_LEVEL_FST};

const UNIVERSE: u32 = 4_096;

/// A bitmap over `UNIVERSE` positions holding every `step`-th position from
/// `first`.
fn bitmap(first: u32, step: u32) -> BitmapValue {
    let mut data = Vec::new();
    let desc = treight::Bitmap::from_sorted_iter(
        (first..UNIVERSE).step_by(step.max(1) as usize),
        UNIVERSE,
        &mut data,
    );
    BitmapValue { desc, data }
}

/// The map of `fields`, each `(name, value count)`, value `j` of field `f`
/// a bitmap with step `j + 2`, so values differ in size.
fn map(fields: &[(&str, usize)]) -> PrefixMap<BitmapValue> {
    let mut entries = Vec::new();
    for (f, &(name, count)) in fields.iter().enumerate() {
        for j in 0..count {
            entries.push((
                format!("{name}=v{j:04}"),
                bitmap((f + j) as u32 % 7, j as u32 + 2),
            ));
        }
    }
    PrefixMap::build(entries).unwrap()
}

fn serialized(map: &PrefixMap<BitmapValue>) -> Vec<u8> {
    bincode::serde::encode_to_vec(map, bincode::config::standard()).unwrap()
}

/// `map` framed at `limit`: the payload and its index.
fn framed(map: &PrefixMap<BitmapValue>, limit: usize) -> (Vec<u8>, PrimaryIndex) {
    let (payload, index) = pack_primary_at(map, ZSTD_LEVEL_FST, limit).unwrap();
    let index = crate::reader::unpack(&index.expect("framed")).unwrap();
    (payload, index)
}

fn open<'a>(payload: &'a [u8], index: &PrimaryIndex) -> Result<Primary<'a>, Error> {
    Primary::framed(
        payload,
        &crate::writer::pack(index, crate::ZSTD_LEVEL_DEFAULT).unwrap(),
    )
}

/// A value's descriptor and bytes, comparable.
fn seen(v: BitmapRef<'_>) -> (String, Vec<u8>) {
    (format!("{:?}", v.desc), v.data.to_vec())
}

fn expected(v: &BitmapValue) -> (String, Vec<u8>) {
    seen(v.into())
}

/// Generated chunks, each with a limit that frames it (in several groups,
/// but for the single field).
fn cases() -> Vec<(&'static str, PrefixMap<BitmapValue>, usize)> {
    let names: Vec<String> = (0..30)
        .map(|i| format!("{}{i:02}", ["a", "b", "c"][i % 3]))
        .collect();
    let small: Vec<(&str, usize)> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), 1 + i % 4))
        .collect();
    vec![
        ("one field", map(&[("level", 40)]), 64),
        ("many small fields", map(&small), 300),
        (
            "one large field among small ones",
            map(&[("a", 3), ("big", 200), ("c", 2), ("d", 1)]),
            2_000,
        ),
        (
            "a field that extends another with a dot",
            map(&[("a", 5), ("a.b", 7), ("a.b.c", 3), ("ab", 4), ("a_", 2)]),
            200,
        ),
    ]
}

#[test]
fn framed_payloads_decode_whole_to_the_same_bytes() {
    for (what, map, limit) in cases() {
        let (payload, index) = framed(&map, limit);
        let groups = index.first_ordinals.len();
        assert!(groups == 1 || what != "one field", "{what}");
        assert!(groups >= 2 || what == "one field", "{what}: several groups");
        assert_eq!(
            zstd::decode_all(&payload[..]).unwrap(),
            serialized(&map),
            "{what}"
        );
        // Old readers deserialize the map from the concatenated frames.
        let old: PrefixMap<BitmapValue> = crate::reader::unpack(&payload).unwrap();
        assert_eq!(old.len(), map.len(), "{what}");
    }
}

#[test]
fn small_chunks_pack_as_before_without_an_index() {
    let small = map(&[("level", 3), ("host", 2)]);
    let (payload, index) = pack_primary(&small, ZSTD_LEVEL_FST).unwrap();
    assert!(index.is_none());
    assert_eq!(
        payload,
        crate::writer::pack(&small, ZSTD_LEVEL_FST).unwrap()
    );
    // Framing depends on the values' bytes alone: just past the limit
    // frames, at the limit does not.
    let values = serialized(&small).len() - parse_tree(&serialized(&small)).unwrap().values_start;
    assert!(
        pack_primary_at(&small, ZSTD_LEVEL_FST, values)
            .unwrap()
            .1
            .is_none()
    );
    assert!(
        pack_primary_at(&small, ZSTD_LEVEL_FST, values - 1)
            .unwrap()
            .1
            .is_some()
    );
    // An empty map has no values and is never framed.
    let empty: PrefixMap<BitmapValue> = PrefixMap::build(Vec::<(&str, _)>::new()).unwrap();
    assert!(
        pack_primary_at(&empty, ZSTD_LEVEL_FST, 0)
            .unwrap()
            .1
            .is_none()
    );
}

/// The field of each group's values, in order.
fn group_fields(map: &PrefixMap<BitmapValue>, index: &PrimaryIndex) -> Vec<Vec<String>> {
    let mut keys = Vec::new();
    map.for_each(|k, _| keys.push(String::from_utf8(k.to_vec()).unwrap()));
    let field = |k: &str| k.split('=').next().unwrap().to_string();
    let mut out = Vec::new();
    for (g, &first) in index.first_ordinals.iter().enumerate() {
        let end = index
            .first_ordinals
            .get(g + 1)
            .map_or(keys.len(), |&e| e as usize);
        let mut fields: Vec<String> = keys[first as usize..end].iter().map(|k| field(k)).collect();
        fields.dedup();
        out.push(fields);
    }
    out
}

#[test]
fn groups_are_cut_at_field_boundaries() {
    for (what, map, limit) in cases() {
        let (_, index) = framed(&map, limit);
        let groups = group_fields(&map, &index);
        // No field is in two groups.
        let mut all: Vec<&String> = groups.iter().flatten().collect();
        let before = all.len();
        all.dedup();
        assert_eq!(all.len(), before, "{what}: {groups:?}");
        // A group of several fields stays within the limit.
        for g in 0..groups.len() {
            let bytes = index.value_byte_starts[g + 1] - index.value_byte_starts[g];
            assert!(
                groups[g].len() == 1 || bytes <= limit as u64,
                "{what}: group {g} {groups:?}"
            );
        }
    }
    // The large field is a group of its own; the small fields after it
    // share one.
    let (what, map, limit) = cases().remove(2);
    let (_, index) = framed(&map, limit);
    assert_eq!(
        group_fields(&map, &index),
        vec![
            vec!["a".to_string()],
            vec!["big".into()],
            vec!["c".into(), "d".into()]
        ],
        "{what}"
    );
    // Dotted names sort before the name they extend (`.` < `=`), and each
    // stays whole.
    let (_, map, _) = cases().remove(3);
    let (_, index) = framed(&map, 0);
    assert_eq!(
        group_fields(&map, &index),
        vec![
            vec!["a.b.c".to_string()],
            vec!["a.b".into()],
            vec!["a".into()],
            vec!["a_".into()],
            vec!["ab".into()],
        ]
    );
}

#[test]
fn the_framed_reader_agrees_with_the_whole_decode() {
    for (what, map, limit) in cases() {
        let (payload, index) = framed(&map, limit);
        let lazy = open(&payload, &index).unwrap();
        let whole = Primary::whole(&payload).unwrap();
        assert!(lazy.is_framed() && !whole.is_framed());
        assert_eq!(lazy.len(), map.len(), "{what}");
        assert_eq!(whole.len(), map.len(), "{what}");
        let groups = index.first_ordinals.len();
        assert_eq!(
            lazy.groups(),
            (groups, 0),
            "{what}: the open decodes the tree only"
        );

        // The first and last value of every group, alone, decode only that
        // group.
        for g in 0..groups {
            let first = u64::from(index.first_ordinals[g]);
            let last = index
                .first_ordinals
                .get(g + 1)
                .map_or(map.len() as u64, |&e| u64::from(e))
                - 1;
            for ordinal in [first, last] {
                let fresh = open(&payload, &index).unwrap();
                let mut key = Vec::new();
                assert!(fresh.key_at(ordinal, &mut key));
                let want = expected(map.get(&key).unwrap());
                assert_eq!(seen(fresh.value(ordinal).unwrap()), want, "{what}");
                assert_eq!(seen(whole.value(ordinal).unwrap()), want, "{what}");
                assert_eq!(fresh.groups(), (groups, 1), "{what}: group {g}");
            }
        }

        // Every key, by exact lookup and by walk.
        let mut walked = Vec::new();
        lazy.prefix_for_each(b"", |key, v| walked.push((key.to_vec(), seen(v))))
            .unwrap();
        let mut want = Vec::new();
        map.for_each(|key, v| want.push((key.to_vec(), expected(v))));
        assert_eq!(walked, want, "{what}");
        for (key, v) in &want {
            assert_eq!(lazy.get(key).unwrap().map(seen).as_ref(), Some(v), "{what}");
            assert_eq!(
                whole.get(key).unwrap().map(seen).as_ref(),
                Some(v),
                "{what}"
            );
        }
        assert_eq!(lazy.groups(), (groups, groups));
        for absent in [&b""[..], b"a", b"zzz=", b"a=v9999"] {
            assert!(lazy.get(absent).unwrap().is_none(), "{what}");
        }
        assert_corrupt(lazy.value(map.len() as u64), "an ordinal past the values");
    }
}

#[test]
fn a_field_walk_decodes_only_its_group() {
    let (_, map, limit) = cases().remove(2);
    let (payload, index) = framed(&map, limit);
    let primary = open(&payload, &index).unwrap();
    let mut n = 0;
    primary.prefix_for_each(b"big=", |_, _| n += 1).unwrap();
    assert_eq!(n, 200);
    assert_eq!(primary.groups(), (3, 1));
    // Keys alone decode nothing.
    let mut keys = 0;
    primary.for_each_key(b"", |_| keys += 1);
    assert_eq!(keys, map.len());
    assert_eq!(primary.first_index_with_prefix(b"c="), Some(203));
    assert_eq!(primary.first_index_with_prefix(b"b="), None);
    assert_eq!(primary.groups(), (3, 1));
}

fn assert_corrupt(result: Result<impl Sized, Error>, what: &str) {
    match result {
        Err(Error::CorruptIndex(_)) => {}
        Err(e) => panic!("{what}: expected CorruptIndex, got {e}"),
        Ok(_) => panic!("{what}: expected CorruptIndex, got Ok"),
    }
}

/// Every value of `primary` read.
fn read_all(primary: &Primary<'_>) -> Result<(), Error> {
    for ordinal in 0..primary.len() as u64 {
        primary.value(ordinal)?;
    }
    Ok(())
}

/// Four fields of eight values, framed one field per group.
fn four_groups() -> (PrefixMap<BitmapValue>, Vec<u8>, PrimaryIndex) {
    let map = map(&[("a", 8), ("b", 8), ("c", 8), ("d", 8)]);
    let (payload, index) = framed(&map, 0);
    assert_eq!(index.first_ordinals, vec![0, 8, 16, 24]);
    (map, payload, index)
}

#[test]
fn an_index_that_disagrees_with_its_payload_is_corrupt() {
    let (_, payload, index) = four_groups();
    let edit = |change: &dyn Fn(&mut PrimaryIndex)| {
        let mut bad = index.clone();
        change(&mut bad);
        bad
    };
    let cases: Vec<(&str, PrimaryIndex)> = vec![
        (
            "no groups",
            edit(&|i| {
                i.first_ordinals.clear();
                i.value_byte_starts.truncate(1);
                i.group_frames.truncate(1);
            }),
        ),
        (
            "a short array",
            edit(&|i| {
                i.group_frames.pop();
            }),
        ),
        (
            "ordinals not starting at 0",
            edit(&|i| i.first_ordinals[0] = 1),
        ),
        (
            "ordinals not increasing",
            edit(&|i| i.first_ordinals[2] = 8),
        ),
        (
            "an ordinal at the key count",
            edit(&|i| i.first_ordinals[3] = 32),
        ),
        (
            "a key count the tree disagrees with",
            edit(&|i| i.key_count = 33),
        ),
        (
            "value bytes not starting at 0",
            edit(&|i| i.value_byte_starts[0] = 1),
        ),
        (
            "value bytes not increasing",
            edit(&|i| i.value_byte_starts[2] = i.value_byte_starts[1]),
        ),
        ("an empty tree frame", edit(&|i| i.group_frames[0] = 0)),
        (
            "frame offsets not increasing",
            edit(&|i| i.group_frames[2] = i.group_frames[1]),
        ),
        (
            "frames past the payload",
            edit(&|i| *i.group_frames.last_mut().unwrap() += 1),
        ),
        (
            "frames short of the payload",
            edit(&|i| *i.group_frames.last_mut().unwrap() -= 1),
        ),
        ("a tree frame cut short", edit(&|i| i.group_frames[0] -= 1)),
        (
            "tree bytes the frame disagrees with",
            edit(&|i| i.tree_bytes -= 1),
        ),
    ];
    for (what, bad) in cases {
        assert_corrupt(open(&payload, &bad), what);
    }

    // These open (the tree is intact) and fail the groups they touch.
    let decode_cases: Vec<(&str, PrimaryIndex, u64)> = vec![
        (
            "a group boundary moved by one value",
            edit(&|i| i.first_ordinals[1] = 9),
            0,
        ),
        (
            "value bytes the group disagrees with",
            edit(&|i| i.value_byte_starts[1] += 1),
            0,
        ),
        (
            "a group frame that starts inside another",
            edit(&|i| i.group_frames[2] -= 1),
            8,
        ),
    ];
    for (what, bad, ordinal) in decode_cases {
        let primary = open(&payload, &bad).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_corrupt(primary.value(ordinal), what);
        assert_corrupt(read_all(&primary), what);
    }
}

/// `plain` as one zstd frame, with or without its content checksum.
fn frame_of(plain: &[u8], checksum: bool) -> Vec<u8> {
    let mut c = zstd::bulk::Compressor::new(ZSTD_LEVEL_FST).unwrap();
    c.include_checksum(checksum).unwrap();
    c.compress(plain).unwrap()
}

/// `payload` with frame `f` (0 the tree, `g + 1` group `g`) replaced by
/// `frame`, and `index` shifted to match.
fn replace_frame(payload: &[u8], index: &mut PrimaryIndex, f: usize, frame: &[u8]) -> Vec<u8> {
    let start = if f == 0 {
        0
    } else {
        index.group_frames[f - 1] as usize
    };
    let end = index.group_frames[f] as usize;
    let delta = frame.len() as i64 - (end - start) as i64;
    for o in index.group_frames.iter_mut().skip(f) {
        *o = (*o as i64 + delta) as u64;
    }
    [&payload[..start], frame, &payload[end..]].concat()
}

#[test]
fn a_frame_that_disagrees_with_the_index_is_corrupt() {
    let (map, payload, index) = four_groups();
    let bytes = serialized(&map);
    let values_start = index.tree_bytes as usize;
    let group = |g: usize| {
        let s = values_start + index.value_byte_starts[g] as usize;
        let e = values_start + index.value_byte_starts[g + 1] as usize;
        bytes[s..e].to_vec()
    };

    // The tree without its checksum fails the open.
    let mut bad = index.clone();
    let p = replace_frame(
        &payload,
        &mut bad,
        0,
        &frame_of(&bytes[..values_start], false),
    );
    assert_corrupt(open(&p, &bad), "a tree frame without its checksum");

    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "a group frame without its checksum",
            frame_of(&group(1), false),
        ),
        (
            "a group frame one byte short",
            frame_of(&group(1)[..group(1).len() - 1], true),
        ),
        (
            "a group frame one byte long",
            frame_of(&[&group(1)[..], &[0]].concat(), true),
        ),
        (
            "a group frame that is not zstd",
            vec![0x28, 0xb5, 0x2f, 0xfd, 0x04, 0, 0],
        ),
    ];
    for (what, frame) in cases {
        let mut bad = index.clone();
        let p = replace_frame(&payload, &mut bad, 2, &frame);
        let primary = open(&p, &bad).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_corrupt(primary.value(8), what);
        assert!(primary.value(0).is_ok(), "{what}: group 0 is intact");
        assert!(primary.value(16).is_ok(), "{what}: group 2 is intact");
    }
}

/// A logs-shaped file of `n` rows over `fields` low-card fields of ten
/// values each, written by the index writer.
fn file_with_wide_primary(n: usize, fields: usize) -> Vec<u8> {
    let arena = Bump::new();
    let mut ri = RowIndex::new(&arena, 64);
    for i in 0..n {
        let tokens: Vec<_> = (0..fields)
            .map(|f| ri.intern(None, &format!("f{f:02}=v{}", (i * (f + 1)) % 10)))
            .collect();
        ri.row(1_000 + i as i64, &tokens);
    }
    let (buf, _, _) = IndexWriter::write_into(&ri, Cursor::new(Vec::new()), Vec::new()).unwrap();
    buf.into_inner()
}

fn toc_ids(bytes: &[u8]) -> Vec<[u8; 4]> {
    let toc = chunk_file::Toc::parse(
        bytes,
        chunk_file::container::HEADER_SIZE,
        u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
    )
    .unwrap();
    toc.iter().map(|m| m.id).collect()
}

#[test]
fn the_writer_frames_a_large_primary_and_places_its_index_before_it() {
    let bytes = file_with_wide_primary(3_000, 20);
    assert_eq!(
        &toc_ids(&bytes)[..5],
        &[*b"SUMR", *b"META", *b"TIMS", *b"PRIX", *b"PRIM"]
    );
    let reader = ChunkReader::open(&bytes).unwrap();
    assert!(reader.has_primary_index());
    let lazy = reader.primary_view().unwrap();
    let (groups, decoded) = lazy.groups();
    assert!(groups >= 2 && decoded == 0, "{groups} groups");
    let whole = reader.primary().unwrap();
    assert_eq!(lazy.len(), whole.len());
    whole.for_each(|key, v| {
        assert_eq!(seen(lazy.get(key).unwrap().unwrap()), expected(v));
    });
    // PRIM closes the hot prefix: the cold region starts where it ends.
    let container =
        chunk_file::container::Container::open(&bytes, b"SFST", crate::VERSION).unwrap();
    let prim = container.chunk_meta(*b"PRIM").unwrap();
    assert_eq!(
        reader.cold_region().unwrap().0,
        (prim.offset + prim.size) as usize
    );

    // A small primary stays one stream, with no index.
    let small = file_with_wide_primary(50, 2);
    assert_eq!(
        &toc_ids(&small)[..4],
        &[*b"SUMR", *b"META", *b"TIMS", *b"PRIM"]
    );
    let reader = ChunkReader::open(&small).unwrap();
    assert!(!reader.has_primary_index());
    assert!(!reader.primary_view().unwrap().is_framed());
}

#[test]
fn the_same_rows_write_the_same_primary_in_both_layouts() {
    let whole = with_group_value_bytes(usize::MAX, || file_with_wide_primary(300, 5));
    let framed = with_group_value_bytes(0, || file_with_wide_primary(300, 5));
    let a = ChunkReader::open(&whole).unwrap();
    let b = ChunkReader::open(&framed).unwrap();
    assert!(!a.has_primary_index());
    assert_eq!(b.primary_view().unwrap().groups().0, 5);
    assert_eq!(
        zstd::decode_all(a.primary_raw().unwrap()).unwrap(),
        zstd::decode_all(b.primary_raw().unwrap()).unwrap(),
    );
}

/// A flipped byte in one group's frame fails that group's lookups (by the
/// frame's checksum) and leaves the other groups readable; the whole path
/// catches it by the chunk's crc32; a flip in `PRIX` is caught by its own.
#[test]
fn a_flipped_byte_in_a_file_is_caught_on_both_paths() {
    let bytes = with_group_value_bytes(0, || file_with_wide_primary(300, 4));
    let reader = ChunkReader::open(&bytes).unwrap();
    let primary = reader.primary_view().unwrap();
    assert_eq!(primary.groups().0, 4);
    let Values::Framed(framed) = &primary.values else {
        unreachable!("framed above");
    };
    let index = framed.index.clone();
    let container =
        chunk_file::container::Container::open(&bytes, b"SFST", crate::VERSION).unwrap();
    let prim_at = container.chunk_meta(*b"PRIM").unwrap().offset as usize;
    let prix_at = container.chunk_meta(*b"PRIX").unwrap().offset as usize;
    let crc_error = |e: Error| matches!(&e, Error::CorruptIndex(m) if m.contains("CRC"));

    let mut bad = bytes.clone();
    // The last content byte of group 1's frame, ahead of its checksum.
    bad[prim_at + index.group_frames[2] as usize - 5] ^= 0x01;
    let reader = ChunkReader::open(&bad).unwrap();
    assert!(reader.primary().is_err_and(crc_error));
    let primary = reader.primary_view().unwrap();
    for ordinal in 0..primary.len() as u64 {
        let in_group_1 =
            (index.first_ordinals[1]..index.first_ordinals[2]).contains(&(ordinal as u32));
        if in_group_1 {
            assert_corrupt(primary.value(ordinal), "group 1");
        } else {
            assert!(primary.value(ordinal).is_ok(), "ordinal {ordinal}");
        }
    }

    let mut bad = bytes.clone();
    bad[prix_at + 3] ^= 0x01;
    let reader = ChunkReader::open(&bad).unwrap();
    assert!(reader.primary_view().is_err_and(crc_error));
    assert!(reader.primary().is_ok());
}

#[test]
fn an_index_without_its_primary_chunk_is_corrupt() {
    let mut bytes = file_with_wide_primary(3_000, 20);
    // Rename PRIM in the TOC (the TOC carries no CRC; ids stay unique).
    let toc_end = 12 + 12 * (u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize + 1);
    let at = bytes[12..toc_end]
        .chunks(12)
        .position(|e| &e[..4] == b"PRIM")
        .unwrap();
    bytes[12 + 12 * at + 1] = b'Q';
    let reader = ChunkReader::open(&bytes).unwrap();
    assert_corrupt(reader.primary_view(), "PRIX without PRIM");
}

#[test]
fn the_writer_enforces_the_declared_index() {
    use crate::writer::{ChunkCounts, ChunkWriter, ColumnsPresent};
    let entries = |n: usize| {
        (0..n)
            .map(|i| (format!("f{:02}=v", i % 40), bitmap(i as u32 % 5, 3)))
            .collect::<Vec<_>>()
    };
    let write = |declared: bool, n: usize| -> Result<Vec<u8>, Error> {
        let counts = ChunkCounts {
            primary_index: declared,
            columns: ColumnsPresent::default(),
            trace_id_index: false,
            trace_id_bloom: false,
            event_index: false,
            link_index: false,
            trace_rollup: false,
            trace_rollup_stats: false,
            mid_fields: 0,
            high_fields: 0,
            high_field_indexes: 0,
            stream_batches: 1,
        };
        let mut w = ChunkWriter::new(Cursor::new(Vec::new()), counts)?;
        w.summary(&crate::Summary {
            min_timestamp_s: 0,
            max_timestamp_s: 0,
            record_count: UNIVERSE,
            content_meta: Vec::new(),
        })?;
        w.metadata(&crate::Metadata {
            histogram: crate::Histogram {
                timestamps: Vec::new(),
                counts: Vec::new(),
            },
            id_ranges: crate::IdRanges {
                low_end: crate::KvId(0),
                mid_end: crate::KvId(0),
                high_end: crate::KvId(0),
            },
            tree: crate::SchemaTree::flat(&Vec::new().into()),
            columns: crate::ColumnsTable::default(),
        })?;
        w.timestamps(&[])?;
        w.primary(entries(n))?;
        w.add_stream_batch(&crate::StreamBatch::for_write(&[]))?;
        Ok(w.finish()?.into_inner())
    };
    let large = 40;
    assert!(
        crate::writer::PackedPrimary::new(entries(large))
            .unwrap()
            .is_framed()
    );
    assert!(
        !crate::writer::PackedPrimary::new(entries(2))
            .unwrap()
            .is_framed()
    );
    let bytes = write(true, large).unwrap();
    assert!(ChunkReader::open(&bytes).unwrap().has_primary_index());
    write(false, 2).unwrap();
    assert!(matches!(write(false, large), Err(Error::WriterMisuse(_))));
    assert!(matches!(write(true, 2), Err(Error::WriterMisuse(_))));
}

/// Sizes the index claims (the tree's bytes, a group's value bytes) are
/// checked against the frame before anything of that size is reserved: a
/// crafted index is refused without reserving what it claims.
#[test]
fn a_crafted_index_does_not_size_allocations() {
    const LARGE: usize = 256 << 20;
    const CLAIM: u64 = 3_000_000_000;
    let (_, payload, index) = four_groups();
    let mut tree = index.clone();
    tree.tree_bytes = CLAIM;
    let (got, largest) = crate::tests::alloc_probe::largest_during(|| open(&payload, &tree));
    assert_corrupt(got.map(|_| ()), "a tree of three billion bytes");
    assert!(largest < LARGE, "the tree: {largest} bytes reserved");

    let mut group = index.clone();
    for start in &mut group.value_byte_starts[1..] {
        *start += CLAIM;
    }
    let primary = open(&payload, &group).unwrap();
    let (got, largest) = crate::tests::alloc_probe::largest_during(|| primary.value(0).map(|_| ()));
    assert_corrupt(got, "a group of three billion bytes");
    assert!(largest < LARGE, "the group: {largest} bytes reserved");
}
