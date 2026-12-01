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
