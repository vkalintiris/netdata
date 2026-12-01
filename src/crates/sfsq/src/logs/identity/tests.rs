//! Value-level tests of the record identity: the text form, a file's
//! bounds, and the rank arithmetic over hand-made parts. That the rank holds
//! across indexing and sealing of real WAL files is
//! `tests/logs_record_identity.rs`.

use std::collections::BTreeMap;

use file_registry::{FileId, Identity, InstanceId, MachineId};
use uuid::Uuid;

use super::*;

fn file(instance: u128, seq: u64) -> FileId {
    let identity = Identity::new(
        MachineId::new(Uuid::from_u128(0x1111)).unwrap(),
        InstanceId::new(Uuid::from_u128(instance)).unwrap(),
    );
    FileId::new(identity, 0, seq, 0xabcd)
}

fn id(timestamp_ns: i64, file: FileId, rank: u32) -> RecordId {
    RecordId {
        timestamp_ns,
        file,
        rank,
    }
}

#[test]
fn text_form_round_trips() {
    let cases: BTreeMap<&str, RecordId> = BTreeMap::from([
        ("plain", id(1_764_633_599_123_456_789, file(7, 42), 3)),
        ("negative time", id(-5, file(7, 42), 0)),
        (
            "largest values",
            id(i64::MAX, file(u128::MAX, u64::MAX), u32::MAX),
        ),
        ("smallest time", id(i64::MIN, file(1, 0), 0)),
    ]);
    for (name, record) in cases {
        let text = record.encode();
        assert_eq!(RecordId::decode(&text), Some(record), "{name}: {text}");
    }
}

#[test]
fn text_form_is_exact() {
    let record = id(1_000, file(7, 42), 3);
    let text = record.encode();
    let stem = record.file.to_stem();
    let cases: BTreeMap<&str, (String, Option<RecordId>)> = BTreeMap::from([
        ("canonical", (text.clone(), Some(record))),
        ("empty", (String::new(), None)),
        ("time only", ("1000".to_owned(), None)),
        ("no rank", (format!("1000:{stem}"), None)),
        ("extra field", (format!("{text}:0"), None)),
        ("trailing separator", (format!("{text}:"), None)),
        ("time not a number", (format!("x:{stem}:3"), None)),
        ("time with a sign", (format!("+1000:{stem}:3"), None)),
        ("time padded", (format!("01000:{stem}:3"), None)),
        ("rank padded", (format!("1000:{stem}:03"), None)),
        ("rank too large", (format!("1000:{stem}:4294967296"), None)),
        ("rank negative", (format!("1000:{stem}:-1"), None)),
        ("space", (format!("1000:{stem}:3 "), None)),
        (
            "stem not padded",
            (format!("1000:{}:3", stem.replace("-00000-", "-0-")), None),
        ),
        (
            "stem in upper case",
            (format!("1000:{}:3", stem.to_uppercase()), None),
        ),
        (
            "nil instance",
            (
                format!(
                    "1000:{}-{}-00000-0000000042-000000000000abcd:3",
                    Uuid::from_u128(0x1111).simple(),
                    Uuid::nil().simple()
                ),
                None,
            ),
        ),
        (
            "cursor of the existing request",
            ("1000:42:0:3".to_owned(), None),
        ),
    ]);
    for (name, (input, expected)) in cases {
        assert_eq!(RecordId::decode(&input), expected, "{name}: {input:?}");
    }
}

#[test]
fn order_is_time_then_file_then_rank() {
    let (a, b) = (file(1, 9), file(2, 1));
    let mut ids = vec![
        id(20, a, 0),
        id(10, b, 0),
        id(10, a, 1),
        id(10, a, 0),
        id(20, b, 5),
    ];
    ids.sort();
    assert_eq!(
        ids,
        vec![
            id(10, a, 0),
            id(10, a, 1),
            id(10, b, 0),
            id(20, a, 0),
            id(20, b, 5),
        ]
    );
}

#[test]
fn bounds_cover_the_file_seconds() {
    let f = file(7, 1);
    let summary = |min, max, count| sfst::Summary {
        min_timestamp_s: min,
        max_timestamp_s: max,
        record_count: count,
        content_meta: Vec::new(),
    };
    let cases: BTreeMap<&str, (sfst::Summary, Option<RangeInclusive<RecordId>>)> =
        BTreeMap::from([
            (
                "one second",
                (
                    summary(5, 5, 3),
                    Some(id(5_000_000_000, f, 0)..=id(5_999_999_999, f, u32::MAX)),
                ),
            ),
            (
                "a range",
                (
                    summary(5, 9, 3),
                    Some(id(5_000_000_000, f, 0)..=id(9_999_999_999, f, u32::MAX)),
                ),
            ),
            ("no rows", (summary(5, 9, 0), None)),
        ]);
    for (name, (summary, expected)) in cases {
        assert_eq!(RecordId::bounds(f, &summary), expected, "{name}");
    }
}

/// Two chunks and a tail; time 10 occurs in each of them.
fn wal_rows<'a>(f: FileId, chunk0: &'a [i64], chunk1: &'a [i64], tail: &'a [i64]) -> FileRows<'a> {
    FileRows::new(
        f,
        vec![
            PartTimes::Indexed(chunk0),
            PartTimes::Indexed(chunk1),
            PartTimes::Tail(tail),
        ],
    )
}

#[test]
fn ranks_count_the_earlier_parts() {
    let f = file(7, 1);
    let (chunk0, chunk1, tail) = ([5, 10, 10], [10, 12], [12, 10, 3, 10]);
    let rows = wal_rows(f, &chunk0, &chunk1, &tail);

    let mut all = Vec::new();
    for part in 0..3 {
        all.push(rows.part_ids(part).unwrap());
    }
    assert_eq!(
        all,
        vec![
            vec![id(5, f, 0), id(10, f, 0), id(10, f, 1)],
            vec![id(10, f, 2), id(12, f, 0)],
            vec![id(12, f, 1), id(10, f, 3), id(3, f, 0), id(10, f, 4)],
        ]
    );

    // `id` and `locate` agree with `part_ids` at every position.
    for (part, ids) in all.iter().enumerate() {
        for (position, record) in ids.iter().enumerate() {
            let at = RowAt {
                part,
                position: position as u32,
            };
            assert_eq!(rows.id(at).as_ref(), Some(record), "{at:?}");
            assert_eq!(rows.locate(record), Some(at), "{record:?}");
        }
    }
}

#[test]
fn locate_misses_what_the_file_does_not_hold() {
    let f = file(7, 1);
    let (chunk0, chunk1, tail) = ([5, 10, 10], [10, 12], [12, 10, 3, 10]);
    let rows = wal_rows(f, &chunk0, &chunk1, &tail);
    let cases: BTreeMap<&str, RecordId> = BTreeMap::from([
        ("rank past the last row of that time", id(10, f, 5)),
        ("time not in the file", id(11, f, 0)),
        ("same seq, other instance", id(10, file(8, 1), 0)),
    ]);
    for (name, record) in cases {
        assert_eq!(rows.locate(&record), None, "{name}");
    }
    assert_eq!(
        rows.id(RowAt {
            part: 3,
            position: 0
        }),
        None
    );
    assert_eq!(
        rows.id(RowAt {
            part: 2,
            position: 4
        }),
        None
    );
}

#[test]
fn around_splits_an_indexed_part_at_the_anchor() {
    // File `f` sorts between `lower` and `higher`.
    let (lower, f, higher) = (file(6, 1), file(7, 1), file(8, 1));
    let (chunk0, chunk1, tail) = ([5, 10, 10], [10, 10, 10, 12], [10]);
    let rows = wal_rows(f, &chunk0, &chunk1, &tail);
    // Chunk 1 holds ranks 2, 3 and 4 of time 10, at positions 0 to 2.
    let cases: BTreeMap<&str, (RecordId, Range<u32>)> = BTreeMap::from([
        ("rank in an earlier chunk", (id(10, f, 1), 0..0)),
        ("first rank of the chunk", (id(10, f, 2), 0..1)),
        ("middle rank", (id(10, f, 3), 1..2)),
        ("last rank of the chunk", (id(10, f, 4), 2..3)),
        ("rank in the tail", (id(10, f, 5), 3..3)),
        ("earlier time", (id(7, f, 0), 0..0)),
        ("later time", (id(11, f, 0), 3..3)),
        ("after the last row", (id(13, f, 0), 4..4)),
        ("same time, lower file", (id(10, lower, 9), 0..0)),
        ("same time, higher file", (id(10, higher, 0), 3..3)),
    ]);
    for (name, (anchor, expected)) in cases {
        assert_eq!(rows.around(1, &anchor), Some(expected), "{name}");
    }
    assert_eq!(rows.around(2, &id(10, f, 5)), None, "tail");
    assert_eq!(rows.around(3, &id(10, f, 5)), None, "no such part");
}
