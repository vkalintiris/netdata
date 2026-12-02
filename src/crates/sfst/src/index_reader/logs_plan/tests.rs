//! `classify_values` over one file whose fields are of each class: every
//! class set and the presence set equal what the rows hold.

use std::collections::BTreeMap;

use crate::{IndexReader, IndexWriter, RowIndex};

const ROWS: u32 = 3000;

/// The pairs of row `i` (rows are written in time order): `low` (8 values),
/// `mid` (300 values), `high` (one value per row) on every row but every
/// fifth, and a second `low` value on every seventh row.
fn pairs(i: u32) -> Vec<String> {
    let mut pairs = Vec::new();
    if !i.is_multiple_of(5) {
        pairs.push(format!("low={}", i % 8));
        pairs.push(format!("mid={}", i % 300));
        pairs.push(format!("high={i}"));
    }
    if i.is_multiple_of(7) {
        pairs.push(format!("low={}", 100 + i % 3));
    }
    pairs
}

fn file() -> Vec<u8> {
    let arena = bumpalo::Bump::new();
    let mut rows = RowIndex::new(&arena, crate::DEFAULT_CARDINALITY_THRESHOLD);
    for i in 0..ROWS {
        let mut tokens = Vec::new();
        for kv in pairs(i) {
            tokens.push(rows.intern(None, &kv));
        }
        rows.row(1_700_000_000_000_000_000 + i64::from(i), &tokens);
    }
    let (buf, _, _) =
        IndexWriter::write_into(&rows, std::io::Cursor::new(Vec::new()), Vec::new()).unwrap();
    buf.into_inner()
}

/// Class of a value: its number modulo 3, none for numbers from 100.
fn classify(value: &[u8]) -> Option<usize> {
    let n: u32 = std::str::from_utf8(value).ok()?.parse().ok()?;
    (n < 100).then_some((n % 3) as usize)
}

/// The expected class sets and presence of `field`, from the rows.
fn expected(field: &str) -> (Vec<Vec<u32>>, Vec<u32>) {
    let mut classes = vec![Vec::new(); 3];
    let mut presence = Vec::new();
    for i in 0..ROWS {
        let mut seen = false;
        let mut in_class = [false; 3];
        for kv in pairs(i) {
            let Some(value) = kv.strip_prefix(&format!("{field}=")) else {
                continue;
            };
            seen = true;
            if let Some(class) = classify(value.as_bytes()) {
                in_class[class] = true;
            }
        }
        for (class, hit) in in_class.iter().enumerate() {
            if *hit {
                classes[class].push(i);
            }
        }
        if seen {
            presence.push(i);
        }
    }
    (classes, presence)
}

#[test]
fn classes_and_presence_equal_the_rows_for_every_field_class() {
    let bytes = file();
    let reader = IndexReader::open(&bytes).unwrap();
    let mut tiers = BTreeMap::new();
    for entry in reader.field_table().iter() {
        tiers.insert(entry.name.clone(), entry.tier);
    }
    assert_eq!(
        tiers,
        BTreeMap::from([
            ("low".to_string(), crate::FieldTier::Low),
            ("mid".to_string(), crate::FieldTier::Mid),
            ("high".to_string(), crate::FieldTier::High),
        ])
    );

    for field in ["low", "mid", "high", "absent"] {
        let got = reader.classify_values(field, 3, &mut classify).unwrap();
        let mut classes = Vec::new();
        for set in &got.classes {
            classes.push(set.to_vec());
        }
        assert_eq!(
            (classes, got.presence.to_vec()),
            expected(field),
            "field {field}"
        );
    }
}

/// The first second of the spread file.
const T_S: i64 = 1_700_000_000;

/// The time of row `i` of the spread file: a hundred rows a second, ten
/// milliseconds apart.
fn spread_time(i: u32) -> i64 {
    (T_S + i64::from(i / 100)) * 1_000_000_000 + i64::from(i % 100) * 10_000_000
}

/// The rows of [`pairs`] over thirty seconds.
fn spread_file() -> Vec<u8> {
    let arena = bumpalo::Bump::new();
    let mut rows = RowIndex::new(&arena, crate::DEFAULT_CARDINALITY_THRESHOLD);
    for i in 0..ROWS {
        let mut tokens = Vec::new();
        for kv in pairs(i) {
            tokens.push(rows.intern(None, &kv));
        }
        rows.row(spread_time(i), &tokens);
    }
    let (buf, _, _) =
        IndexWriter::write_into(&rows, std::io::Cursor::new(Vec::new()), Vec::new()).unwrap();
    buf.into_inner()
}

#[test]
fn positions_before_edges_count_the_records_before_each() {
    let bytes = spread_file();
    let reader = IndexReader::open(&bytes).unwrap();
    let s = |seconds: i64| seconds * 1_000_000_000;
    let edges = [
        s(T_S - 1),
        s(T_S),
        s(T_S + 1),
        s(T_S + 1) + 500_000_000,
        s(T_S + 5),
        s(T_S + 30),
        s(T_S + 31),
    ];
    assert_eq!(
        reader.positions_before(&edges).unwrap(),
        vec![0, 0, 100, 150, 500, 3000, 3000]
    );
}

/// Per value of `field`, its count among the rows of `scope` in each range,
/// and per range the rows of `scope` with any value; values without a row
/// are left out.
fn expected_counts(
    field: &str,
    scope: &[u32],
    ranges: &[(u32, u32)],
) -> (BTreeMap<String, Vec<u64>>, Vec<u64>) {
    let mut values: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    let mut with_field = vec![0; ranges.len()];
    for &i in scope {
        let Some(r) = ranges.iter().position(|&(lo, hi)| (lo..hi).contains(&i)) else {
            continue;
        };
        let mut seen = Vec::new();
        for kv in pairs(i) {
            if let Some(value) = kv.strip_prefix(&format!("{field}="))
                && !seen.contains(&value.to_string())
            {
                seen.push(value.to_string());
                values
                    .entry(value.to_string())
                    .or_insert(vec![0; ranges.len()])[r] += 1;
            }
        }
        if !seen.is_empty() {
            with_field[r] += 1;
        }
    }
    (values, with_field)
}

#[test]
fn values_are_counted_per_range_under_a_callers_set() {
    let bytes = spread_file();
    let reader = IndexReader::open(&bytes).unwrap();
    let scope: Vec<u32> = (0..ROWS).filter(|i| i.is_multiple_of(3)).collect();
    let set = crate::PositionSet::from_sorted(scope.clone(), ROWS);
    let ranges = [(0, 100), (100, 100), (100, 1000), (1000, 2990)];

    // The set's own count per range.
    let mut own = vec![0; ranges.len()];
    for &i in &scope {
        if let Some(r) = ranges.iter().position(|&(lo, hi)| (lo..hi).contains(&i)) {
            own[r] += 1;
        }
    }
    assert_eq!(set.range_counts(&ranges), own);

    for field in ["low", "mid", "absent"] {
        let crate::FieldCounts::Counted(got) = reader.count_values(field, &set, &ranges).unwrap()
        else {
            panic!("{field} is counted");
        };
        let mut values = BTreeMap::new();
        for (v, value) in got.values.iter().enumerate() {
            values.insert(
                value.clone(),
                got.counts[v * ranges.len()..(v + 1) * ranges.len()].to_vec(),
            );
        }
        assert_eq!(
            (values, got.with_field),
            expected_counts(field, &scope, &ranges),
            "field {field}"
        );
    }

    // A scope holding every position of the ranges: the values are counted
    // from their own bitmaps and the rows with a value from their union's
    // count, without building it.
    let window: Vec<u32> = (100..2990).collect();
    let window_set = crate::PositionSet::range(100, 2990, ROWS);
    let inside = [(100, 100), (100, 1000), (1000, 2990)];
    for field in ["low", "mid", "absent"] {
        let crate::FieldCounts::Counted(got) =
            reader.count_values(field, &window_set, &inside).unwrap()
        else {
            panic!("{field} is counted");
        };
        let mut values = BTreeMap::new();
        for (v, value) in got.values.iter().enumerate() {
            values.insert(
                value.clone(),
                got.counts[v * inside.len()..(v + 1) * inside.len()].to_vec(),
            );
        }
        assert_eq!(
            (values, got.with_field),
            expected_counts(field, &window, &inside),
            "field {field} under the whole window"
        );
    }

    // One value per row but every fifth: 2,400 distinct values.
    assert_eq!(
        reader.count_values("high", &set, &ranges).unwrap(),
        crate::FieldCounts::Uncountable { distinct: 2400 }
    );
}

/// A small xorshift generator: the generated files are the same on every run.
struct Gen(u64);

impl Gen {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// The pairs of the rows of one generated file, in time order: five fields
/// of different classes (with a threshold of 4: up to 3 values low, up to 39
/// mid), each present on part of the rows, where `multi` fields sometimes
/// hold two distinct values in a record and every field sometimes repeats
/// one value in a record.
fn generated_rows(g: &mut Gen) -> Vec<Vec<String>> {
    let rows = 1 + g.below(600) as usize;
    let fields = [
        ("a", 3, false),
        ("b", 3, true),
        ("c", 30, false),
        ("d", 30, true),
        ("e", 2, false),
    ];
    let mut out = Vec::with_capacity(rows);
    for _ in 0..rows {
        let mut pairs = Vec::new();
        for &(name, values, multi) in &fields {
            if g.below(4) == 0 {
                continue;
            }
            let value = g.below(values);
            pairs.push(format!("{name}={value}"));
            if multi && g.below(5) == 0 {
                pairs.push(format!("{name}={}", (value + 1) % values));
            }
            if g.below(9) == 0 {
                pairs.push(format!("{name}={value}"));
            }
        }
        out.push(pairs);
    }
    out
}

/// One file of `rows` (one row per millisecond), with or without `MVAL`.
fn generated_file(rows: &[Vec<String>], multi_valued: bool) -> Vec<u8> {
    let arena = bumpalo::Bump::new();
    let mut index = RowIndex::new(&arena, 4);
    for (i, pairs) in rows.iter().enumerate() {
        let mut tokens = Vec::new();
        for kv in pairs {
            tokens.push(index.intern(None, kv));
        }
        index.row(1_700_000_000_000_000_000 + i as i64 * 1_000_000, &tokens);
    }
    index.write_multi_valued = multi_valued;
    let (buf, _, _) =
        IndexWriter::write_into(&index, std::io::Cursor::new(Vec::new()), Vec::new()).unwrap();
    buf.into_inner()
}

/// The names of the fields some row holds two distinct values of.
fn multi_valued_names(rows: &[Vec<String>]) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for pairs in rows {
        let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
        for kv in pairs {
            let (name, value) = kv.split_once('=').unwrap();
            if let Some(&other) = seen.get(name)
                && other != value
            {
                names.insert(name.to_string());
            }
            seen.insert(name, value);
        }
    }
    names.into_iter().collect()
}

#[test]
fn multi_valued_fields_list_exactly_the_fields_a_record_holds_twice() {
    let mut g = Gen(0x5eed_0001);
    for case in 0..200 {
        let rows = generated_rows(&mut g);
        let bytes = generated_file(&rows, true);
        let reader = IndexReader::open(&bytes).unwrap();
        let listed = reader.sfst.multi_valued().unwrap().expect("written");
        let mut names = Vec::new();
        for position in listed {
            names.push(reader.field_table()[position as usize].name.clone());
        }
        names.sort();
        let mut expected = Vec::new();
        for name in multi_valued_names(&rows) {
            let tier = reader.field_table().get(&name).unwrap().tier;
            if tier != crate::FieldTier::High {
                expected.push(name);
            }
        }
        assert_eq!(names, expected, "case {case}");
        // The reframe tool's list, found from the rows, is the writer's.
        let from_rows: Vec<u32> =
            crate::reader::unpack(&crate::index_writer::multi_valued_chunk(&bytes).unwrap())
                .unwrap();
        assert_eq!(
            Some(from_rows),
            reader.sfst.multi_valued().unwrap(),
            "case {case}"
        );

        let without = generated_file(&rows, false);
        assert_eq!(
            IndexReader::open(&without)
                .unwrap()
                .sfst
                .multi_valued()
                .unwrap(),
            None,
            "case {case}"
        );
    }
}

#[test]
fn values_counted_through_multi_valued_fields_equal_the_union_count() {
    let mut g = Gen(0x5eed_0002);
    for case in 0..200 {
        let rows = generated_rows(&mut g);
        let total = rows.len() as u32;
        let with = generated_file(&rows, true);
        let without = generated_file(&rows, false);
        let with = IndexReader::open(&with).unwrap();
        let without = IndexReader::open(&without).unwrap();

        // Ranges: the whole file, its halves with an empty one between, and
        // one past the end.
        let half = total / 2;
        let layouts: [Vec<(u32, u32)>; 3] = [
            vec![(0, total)],
            vec![(0, half), (half, half), (half, total)],
            vec![(half, total + 7)],
        ];
        let mut subset = Vec::new();
        for i in 0..total {
            if g.below(3) != 0 {
                subset.push(i);
            }
        }
        let scopes = [
            crate::PositionSet::range(0, total, total),
            crate::PositionSet::from_sorted(subset, total),
        ];
        for field in ["a", "b", "c", "d", "e", "absent"] {
            for scope in &scopes {
                for ranges in &layouts {
                    let got = with.count_values(field, scope, ranges).unwrap();
                    let union = without.count_values(field, scope, ranges).unwrap();
                    assert_eq!(got, union, "case {case}, field {field}, ranges {ranges:?}");
                }
            }
        }
    }
}

/// The file `good`, of low-class fields and one stream batch, rewritten with
/// `list` as its `MVAL`.
fn with_multi_valued(good: &[u8], list: &[u32]) -> Vec<u8> {
    let reader = IndexReader::open(good).unwrap();
    let mut primary = Vec::new();
    for (kv, bitmap) in reader.primary_prefix(b"").unwrap() {
        let value = crate::BitmapValue {
            desc: bitmap.desc,
            data: bitmap.data.to_vec(),
        };
        primary.push((kv, value));
    }
    let counts = crate::writer::ChunkCounts {
        primary_index: false,
        columns: crate::writer::ColumnsPresent::default(),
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
    let extras = crate::writer::ChunkExtras {
        time_index: false,
        multi_valued: true,
    };
    let mut w =
        crate::writer::ChunkWriter::with_extras(std::io::Cursor::new(Vec::new()), counts, extras)
            .unwrap();
    w.summary(reader.summary()).unwrap();
    w.metadata(reader.metadata()).unwrap();
    w.timestamps(reader.load_timestamps().unwrap().as_slice())
        .unwrap();
    w.primary(primary).unwrap();
    w.multi_valued(list).unwrap();
    w.add_stream_batch(&reader.load_stream_batch(0).unwrap())
        .unwrap();
    w.finish().unwrap().into_inner()
}

#[test]
fn a_malformed_multi_valued_list_is_refused() {
    let rows = vec![
        vec!["a=1".to_string(), "b=1".to_string()],
        vec!["a=2".to_string(), "b=2".to_string()],
    ];
    let good = generated_file(&rows, true);
    let reader = IndexReader::open(&good).unwrap();
    let table: Vec<(String, crate::FieldTier)> = reader
        .field_table()
        .iter()
        .map(|f| (f.name.clone(), f.tier))
        .collect();
    assert_eq!(
        table,
        vec![
            ("a".into(), crate::FieldTier::Low),
            ("b".into(), crate::FieldTier::Low)
        ]
    );

    let scope = crate::PositionSet::range(0, 2, 2);
    for (list, ok) in [
        (vec![], true),
        (vec![1], true),
        (vec![0, 1], true),
        (vec![1, 0], false),
        (vec![1, 1], false),
        (vec![2], false),
    ] {
        let bytes = with_multi_valued(&good, &list);
        let reader = IndexReader::open(&bytes).unwrap();
        let got = reader.count_values("a", &scope, &[(0, 2)]);
        assert_eq!(got.is_ok(), ok, "list {list:?}: {got:?}");
        if let Err(e) = got {
            assert!(
                matches!(e, crate::Error::CorruptIndex(_)),
                "list {list:?}: {e}"
            );
        }
    }
}

/// A `MVAL` that leaves out a field a record holds twice makes the sum of
/// its values' counts pass the records they are in: the file is refused as
/// corrupt by that count, under any scope and ranges where it shows, and
/// counts as before where it does not.
#[test]
fn counts_that_contradict_the_records_are_refused() {
    // Record 1 holds `a` twice; `MVAL` lists only `b`.
    let rows = vec![
        vec!["a=1".to_string(), "b=1".to_string()],
        vec!["a=1".to_string(), "a=2".to_string(), "b=2".to_string()],
        vec!["a=3".to_string()],
    ];
    let good = generated_file(&rows, true);
    let bytes = with_multi_valued(&good, &[1]);
    let reader = IndexReader::open(&bytes).unwrap();

    let all = crate::PositionSet::range(0, 3, 3);
    let some = crate::PositionSet::from_sorted(vec![1, 2], 3);
    let others = crate::PositionSet::from_sorted(vec![0, 2], 3);
    // Per case: the field, the scope, the ranges; whether refused.
    type Case<'s> = (&'s str, &'s crate::PositionSet, Vec<(u32, u32)>, bool);
    let cases: BTreeMap<&str, Case<'_>> = BTreeMap::from([
        ("every record", ("a", &all, vec![(0, 3)], true)),
        ("by record", ("a", &all, vec![(0, 1), (1, 2), (2, 3)], true)),
        (
            "a scope holding the record",
            ("a", &some, vec![(0, 3)], true),
        ),
        ("a scope without it", ("a", &others, vec![(0, 3)], false)),
        (
            "ranges without it",
            ("a", &all, vec![(0, 1), (2, 3)], false),
        ),
        ("a field it lists", ("b", &all, vec![(0, 3)], false)),
    ]);
    for (name, (field, scope, ranges, refused)) in cases {
        let got = reader.count_values(field, scope, &ranges);
        assert_eq!(
            matches!(got, Err(crate::Error::CorruptIndex(_))),
            refused,
            "{name}: {got:?}"
        );
    }
}
