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
