//! Tests for the high-level `Bitmap` layer (bitmap.rs): the `RawBitmap`
//! descriptor plus `inverted` flag that lets dense sets store their
//! complement. Pinned here:
//!
//! - Query results are representation-independent: `contains`, `len` and
//!   `is_empty` answer the same whether the set is stored directly or as
//!   its complement, and `is_inverted` reports which form is in use.
//! - `contains` rejects out-of-range values before the flag flips the
//!   answer — even `full`, which contains every in-range value, excludes
//!   everything at or past the universe.
//! - `and`/`or` dispatch on the two inverted flags (the De Morgan tables
//!   in bitmap.rs), pinned per combination and exhaustively against a
//!   plain set oracle over the same logical operands.
//! - `and_not` = `and` with the complemented rhs, across flag
//!   combinations and the full/empty identities.
//! - `empty`/`full` carry their state in the flag alone over an empty raw
//!   tree; boolean short-circuits against them return identity results,
//!   `and` with a full operand copying the other side's tree bytes into
//!   `out`.
//! - An inverted `is_empty` holds only for a stored tree of the whole
//!   universe: rejected on blob length, counted when the length matches
//!   (a same-length tree can still miss values), up to depth 7; the
//!   full-tree length equals `estimate_data_size` over the universe.
//! - A double `complement()` round-trips to the original set.
//! - `union_many` is the fold of `or` over every mix of shapes and input
//!   counts, and over normal parts alone it writes the fold's very bytes.
//! - `and_range_counts` equals `and` followed by `range_cardinality`, for
//!   scopes and values of every shape and form, overlapping values, one to
//!   hundreds of values, and ranges of every kind; as a proptest too.
//! - `from_range` holds exactly the range, follows the half-universe
//!   complement rule, and stores the same bytes as the direct builder
//!   over the stored set, exhaustively in small universes, at large ones
//!   up to `u32::MAX`, and as a proptest.
//!
//! The raw tree layer itself is pinned in tests_raw.rs; the roaring
//! bridge in tests_roaring.rs (feature `roaring`).
use crate::*;
use proptest::prelude::*;

// ── single-bitmap queries ─────────────────────────────────────────

/// A directly stored bitmap contains exactly its stored values: present
/// values hit, absent and out-of-range values miss.
#[test]
fn test_bitmap_contains_normal() {
    let mut data = Vec::new();
    let bm = Bitmap::from_sorted_iter([10, 20, 30].into_iter(), 64, &mut data);
    assert!(bm.contains(&data, 10));
    assert!(bm.contains(&data, 20));
    assert!(bm.contains(&data, 30));
    assert!(!bm.contains(&data, 0));
    assert!(!bm.contains(&data, 15));
    assert!(!bm.is_inverted());
}

/// The complement-stored form of the same set answers the opposite way:
/// stored (clear) values miss, every other value in the universe hits.
#[test]
fn test_bitmap_contains_inverted() {
    let mut data = Vec::new();
    let bm = Bitmap::from_sorted_iter_complemented([10, 20, 30].into_iter(), 64, &mut data);
    assert!(!bm.contains(&data, 10));
    assert!(!bm.contains(&data, 20));
    assert!(!bm.contains(&data, 30));
    assert!(bm.contains(&data, 0));
    assert!(bm.contains(&data, 15));
    assert!(bm.contains(&data, 63));
    assert!(bm.is_inverted());
}

/// Out-of-range values are never contained, whatever the representation:
/// the universe bound is checked before the inverted flag flips the
/// answer — so `full`, which contains every in-range value, still rejects
/// everything at or past the universe.
#[test]
fn test_bitmap_contains_out_of_bounds() {
    let mut data = Vec::new();
    let normal = Bitmap::from_sorted_iter([0, 1, 2].into_iter(), 5, &mut data);
    assert!(!normal.contains(&data, 5));
    assert!(!normal.contains(&data, 100));

    let mut data2 = Vec::new();
    let inverted = Bitmap::from_sorted_iter_complemented([1].into_iter(), 5, &mut data2);
    assert!(inverted.contains(&data2, 0));
    assert!(!inverted.contains(&data2, 1));
    assert!(inverted.contains(&data2, 4));
    assert!(!inverted.contains(&data2, 5));
    assert!(!inverted.contains(&data2, 100));

    let full = Bitmap::full(5);
    let empty_data: Vec<u8> = Vec::new();
    assert!(full.contains(&empty_data, 0));
    assert!(full.contains(&empty_data, 4));
    assert!(!full.contains(&empty_data, 5));
    assert!(!full.contains(&empty_data, u32::MAX));
}

/// `len` counts logical set bits: the stored count when directly stored,
/// universe minus stored count when complement-stored (3 clear of 64
/// means 61 set).
#[test]
fn test_bitmap_len() {
    let mut data = Vec::new();
    let bm = Bitmap::from_sorted_iter([10, 20, 30].into_iter(), 64, &mut data);
    assert_eq!(bm.len(&data), 3);

    let mut data2 = Vec::new();
    let bm = Bitmap::from_sorted_iter_complemented([10, 20, 30].into_iter(), 64, &mut data2);
    assert_eq!(bm.len(&data2), 61);
}

/// `empty` and `full` are pure flag states over an empty raw tree: with a
/// zero-byte data buffer, empty reports no bits and full behaves as if
/// every value in the universe were set.
#[test]
fn test_bitmap_empty_full() {
    let bm = Bitmap::empty(64);
    let empty_data: Vec<u8> = Vec::new();
    assert!(bm.is_empty(&empty_data));
    assert_eq!(bm.len(&empty_data), 0);
    assert!(!bm.contains(&empty_data, 0));

    let bm = Bitmap::full(64);
    assert!(!bm.is_empty(&empty_data));
    assert_eq!(bm.len(&empty_data), 64);
    for i in 0..64 {
        assert!(bm.contains(&empty_data, i));
    }
}

/// The full-tree length `is_empty` compares against equals the builder's
/// size for the whole universe: the empty universe, both sides of every
/// depth boundary up to 7, and a few sizes between.
#[test]
fn test_full_tree_len_matches_estimate() {
    let mut universes = vec![0u32, 100, 1000, 30_000, 1_000_000];
    for depth in 1..=7u32 {
        let top = 1u32 << (3 * depth);
        universes.extend([top - 1, top, top + 1]);
    }
    for u in universes {
        assert_eq!(
            crate::bitmap::full_tree_len(u),
            estimate_data_size(u, 0..u),
            "u={u}"
        );
    }
}

/// An inverted bitmap is empty only when its stored tree holds the whole
/// universe. `is_empty` rejects any other blob length without walking, but
/// a tree of the full tree's length can still miss values (a leaf keeps
/// another bit), so that case must fall through to the count. Pinned at
/// every depth up to 7, on and between the depth boundaries, together with
/// `and`/`or`, which consult `is_empty` for their short-circuits.
#[test]
fn test_bitmap_inverted_is_empty() {
    let universes = [
        1, 2, 7, 8, 9, 16, 63, 64, 65, 100, 511, 512, 513, 4095, 4096, 4097, 32768, 32769, 262_144,
        262_145, 2_097_152,
    ];
    for u in universes {
        let mut full_data = Vec::new();
        let full = Bitmap::from_sorted_iter_complemented(0..u, u, &mut full_data);
        assert!(full.is_empty(&full_data), "u={u}: every value stored");
        assert_eq!(full.len(&full_data), 0, "u={u}");

        if u < 2 {
            continue;
        }

        // Value 0 shares its leaf with value 1, so the blob keeps its length.
        let mut same_len = Vec::new();
        let one = Bitmap::from_sorted_iter_complemented(1..u, u, &mut same_len);
        assert_eq!(same_len.len(), full_data.len(), "u={u}");
        assert!(
            !one.is_empty(&same_len),
            "u={u}: same length, value 0 missing"
        );
        assert_eq!(one.len(&same_len), 1, "u={u}");

        let mut zero_data = Vec::new();
        let zero = Bitmap::from_sorted_iter([0].into_iter(), u, &mut zero_data);
        let mut out = Vec::new();
        let and = one.and(&same_len, &zero, &zero_data, &mut out);
        assert!(
            !and.is_empty(&out) && and.contains(&out, 0) && and.len(&out) == 1,
            "u={u}: and"
        );
        let mut out = Vec::new();
        let and = full.and(&full_data, &zero, &zero_data, &mut out);
        assert!(
            and.is_empty(&out),
            "u={u}: and with an empty inverted operand"
        );
        let mut out = Vec::new();
        let or = full.or(&full_data, &one, &same_len, &mut out);
        assert!(
            or.contains(&out, 0) && or.len(&out) == 1,
            "u={u}: or with an empty inverted operand"
        );

        if u > 8 {
            // A whole leaf missing: a shorter blob, rejected on length.
            let mut short = Vec::new();
            let eight = Bitmap::from_sorted_iter_complemented(8..u, u, &mut short);
            assert!(short.len() < full_data.len(), "u={u}");
            assert!(!eight.is_empty(&short), "u={u}: first leaf missing");
            assert_eq!(eight.len(&short), 8, "u={u}");
        }
    }
}

// ── from_range: density-aware construction ────────────────────────

/// The stored set `from_range(start..end)` must produce, per its
/// half-universe rule: the range itself, or its complement
/// `[0, start) ∪ [end, universe)` when the range covers more than half
/// the universe. Returns (stored bytes, inverted) built by the direct
/// builder — the byte reference for the tests below.
fn from_range_reference(start: u32, end: u32, universe: u32) -> (Vec<u8>, bool) {
    let mut data = Vec::new();
    if start >= end {
        return (data, false);
    }
    if (end - start) as u64 > universe as u64 / 2 {
        RawBitmap::from_sorted_iter((0..start).chain(end..universe), universe, &mut data);
        (data, true)
    } else {
        RawBitmap::from_sorted_iter(start..end, universe, &mut data);
        (data, false)
    }
}

/// Assert `bm` holds exactly `start..end`: the count over the whole
/// universe and inside the range both equal the range length.
fn assert_holds_range(bm: &Bitmap, data: &[u8], start: u32, end: u32, label: &str) {
    let want = end.saturating_sub(start) as u64;
    assert_eq!(bm.len(data), want, "{label}: len");
    assert_eq!(
        bm.range_cardinality(data, start..end.max(start)),
        want,
        "{label}: range_cardinality"
    );
}

/// For every start..end in universes at each level boundary: the set is
/// exactly the range, `is_inverted` follows the half-universe rule, and
/// the stored bytes equal the direct builder's over the stored set.
#[test]
fn test_bitmap_from_range_exhaustive() {
    for universe in [1u32, 2, 7, 8, 9, 63, 64, 65, 100, 511, 512, 513] {
        for start in 0..=universe {
            for end in start..=universe {
                let label = format!("universe={universe} range={start}..{end}");
                let mut data = Vec::new();
                let bm = Bitmap::from_range(start..end, universe, &mut data);
                assert_holds_range(&bm, &data, start, end, &label);
                assert_eq!(
                    (data, bm.is_inverted()),
                    from_range_reference(start, end, universe),
                    "{label}"
                );
            }
        }
    }
}

/// The same pin at large universes, including the 11-level `u32::MAX`
/// tree: direct ranges, one-piece complements (a range touching either
/// end) and two-piece complements.
#[test]
fn test_bitmap_from_range_large_universes() {
    let cases: [(u32, u32, u32); 8] = [
        (1 << 24, 12_345, 112_345),
        (1 << 24, 5, (1 << 24) - 7),
        (1 << 24, 0, (1 << 24) - 70_000),
        (1 << 24, 70_000, 1 << 24),
        (u32::MAX, (1 << 30) - 3, (1 << 30) + 70_000),
        (u32::MAX, 0, u32::MAX - 5),
        (u32::MAX, 10, u32::MAX),
        (u32::MAX, 40_000, u32::MAX - 40_000),
    ];
    for (universe, start, end) in cases {
        let label = format!("universe={universe} range={start}..{end}");
        let mut data = Vec::new();
        let bm = Bitmap::from_range(start..end, universe, &mut data);
        assert_holds_range(&bm, &data, start, end, &label);
        assert_eq!(
            (data, bm.is_inverted()),
            from_range_reference(start, end, universe),
            "{label}"
        );
    }
}

/// Bound forms normalize to a half-open range: inclusive ends widen by
/// one, unbounded ends span the universe, ends past it clamp, and empty
/// or reversed ranges yield the empty set. The whole universe is the
/// inverted empty tree: zero stored bytes.
#[test]
fn test_bitmap_from_range_bounds() {
    let u = 64;

    let mut data = Vec::new();
    let bm = Bitmap::from_range(5..=10, u, &mut data);
    assert_holds_range(&bm, &data, 5, 11, "5..=10");

    let mut data = Vec::new();
    let bm = Bitmap::from_range(..10, u, &mut data);
    assert_holds_range(&bm, &data, 0, 10, "..10");

    let mut data = Vec::new();
    let bm = Bitmap::from_range(60.., u, &mut data);
    assert_holds_range(&bm, &data, 60, 64, "60..");

    let mut data = Vec::new();
    let bm = Bitmap::from_range(10..1000, u, &mut data);
    assert_holds_range(&bm, &data, 10, 64, "10..1000");
    assert!(bm.is_inverted());

    let mut data = Vec::new();
    let bm = Bitmap::from_range(.., u, &mut data);
    assert_holds_range(&bm, &data, 0, 64, "..");
    assert!(bm.is_inverted() && data.is_empty());

    let mut data = Vec::new();
    let bm = Bitmap::from_range(10..10, u, &mut data);
    assert!(bm.is_empty(&data) && !bm.is_inverted() && data.is_empty());

    // The reversed range is deliberate: `start > end` is empty, not a
    // panic or a wraparound.
    #[allow(clippy::reversed_empty_ranges)]
    let reversed = 20..10;
    let mut data = Vec::new();
    let bm = Bitmap::from_range(reversed, u, &mut data);
    assert!(bm.is_empty(&data) && data.is_empty());
}

proptest! {
    /// Generated windows at every tree depth, sized so the stored set
    /// stays small: direct ranges up to 20,000 values, and complements
    /// whose two pieces hold up to 20,000 values together.
    #[test]
    fn bitmap_from_range_matches_reference(
        universe in crate::tests_raw::arb_universe(),
        start_frac in 0.0f64..=1.0,
        len in 0u32..=20_000,
        complement in any::<bool>(),
        head in 0u32..=10_000,
        tail in 0u32..=10_000,
    ) {
        let (start, end) = if complement {
            let start = head.min(universe);
            (start, universe.saturating_sub(tail).max(start))
        } else {
            let start = (universe as f64 * start_frac) as u32;
            (start, start.saturating_add(len).min(universe))
        };
        let mut data = Vec::new();
        let bm = Bitmap::from_range(start..end, universe, &mut data);
        prop_assert_eq!(bm.len(&data), (end - start) as u64);
        prop_assert_eq!((data, bm.is_inverted()), from_range_reference(start, end, universe));
    }
}

// ── boolean ops: the De Morgan and/or tables ──────────────────────
/// De Morgan row N&N: a raw intersection, result normal.
/// {0,1,2,3} ∩ {2,3,4,5} = {2,3}.
#[test]
fn test_bitmap_and_nn() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter([0, 1, 2, 3].into_iter(), 64, &mut da);
    let mut db = Vec::new();
    let b = Bitmap::from_sorted_iter([2, 3, 4, 5].into_iter(), 64, &mut db);
    let mut out = Vec::new();
    let c = a.and(&da, &b, &db, &mut out);
    assert!(!c.is_inverted());
    assert_eq!(c.len(&out), 2);
    assert!(c.contains(&out, 2));
    assert!(c.contains(&out, 3));
    assert!(!c.contains(&out, 0));
    assert!(!c.contains(&out, 4));
}

/// De Morgan row N&I: lowered to a raw difference, result normal.
/// {0,1,2,3} ∩ ¬{2,3} = {0,1}.
#[test]
fn test_bitmap_and_ni() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter([0, 1, 2, 3].into_iter(), 64, &mut da);
    let mut db = Vec::new();
    let b = Bitmap::from_sorted_iter_complemented([2, 3].into_iter(), 64, &mut db);
    let mut out = Vec::new();
    let c = a.and(&da, &b, &db, &mut out);
    assert!(!c.is_inverted());
    assert_eq!(c.len(&out), 2);
    assert!(c.contains(&out, 0));
    assert!(c.contains(&out, 1));
    assert!(!c.contains(&out, 2));
    assert!(!c.contains(&out, 3));
}

/// De Morgan row I&N: the inverted lhs's stored tree is subtracted from
/// the rhs's, result normal. ¬{2,3} ∩ {0,1,2,3} = {0,1}.
#[test]
fn test_bitmap_and_in() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter_complemented([2, 3].into_iter(), 64, &mut da);
    let mut db = Vec::new();
    let b = Bitmap::from_sorted_iter([0, 1, 2, 3].into_iter(), 64, &mut db);
    let mut out = Vec::new();
    let c = a.and(&da, &b, &db, &mut out);
    assert!(!c.is_inverted());
    assert_eq!(c.len(&out), 2);
    assert!(c.contains(&out, 0));
    assert!(c.contains(&out, 1));
    assert!(!c.contains(&out, 2));
}

/// De Morgan row I&I: lowered to a raw union, result inverted.
/// ¬{0,1} ∩ ¬{2,3} = ¬{0,1,2,3} = {4..63}.
#[test]
fn test_bitmap_and_ii() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter_complemented([0, 1].into_iter(), 64, &mut da);
    let mut db = Vec::new();
    let b = Bitmap::from_sorted_iter_complemented([2, 3].into_iter(), 64, &mut db);
    let mut out = Vec::new();
    let c = a.and(&da, &b, &db, &mut out);
    assert!(c.is_inverted());
    assert!(!c.contains(&out, 0));
    assert!(!c.contains(&out, 1));
    assert!(!c.contains(&out, 2));
    assert!(!c.contains(&out, 3));
    assert!(c.contains(&out, 4));
    assert!(c.contains(&out, 63));
}

/// De Morgan row N|N: a raw union, result normal.
/// {0,1} ∪ {2,3} = {0,1,2,3}.
#[test]
fn test_bitmap_or_nn() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter([0, 1].into_iter(), 64, &mut da);
    let mut db = Vec::new();
    let b = Bitmap::from_sorted_iter([2, 3].into_iter(), 64, &mut db);
    let mut out = Vec::new();
    let c = a.or(&da, &b, &db, &mut out);
    assert!(!c.is_inverted());
    assert_eq!(c.len(&out), 4);
    assert!(c.contains(&out, 0));
    assert!(c.contains(&out, 3));
    assert!(!c.contains(&out, 4));
}

/// De Morgan row N|I: lowered to an inverted difference.
/// {10,20} ∪ ¬{5,10,15} = ¬{5,15}, result inverted.
#[test]
fn test_bitmap_or_ni() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter([10, 20].into_iter(), 64, &mut da);
    let mut db = Vec::new();
    let b = Bitmap::from_sorted_iter_complemented([5, 10, 15].into_iter(), 64, &mut db);
    let mut out = Vec::new();
    let c = a.or(&da, &b, &db, &mut out);
    assert!(c.is_inverted());
    assert!(!c.contains(&out, 5));
    assert!(c.contains(&out, 10));
    assert!(!c.contains(&out, 15));
    assert!(c.contains(&out, 20));
    assert!(c.contains(&out, 0));
    assert!(c.contains(&out, 63));
}

/// De Morgan row I|N, mirror of N|I: ¬{5,10,15} ∪ {10,20} = ¬{5,15},
/// result inverted.
#[test]
fn test_bitmap_or_in() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter_complemented([5, 10, 15].into_iter(), 64, &mut da);
    let mut db = Vec::new();
    let b = Bitmap::from_sorted_iter([10, 20].into_iter(), 64, &mut db);
    let mut out = Vec::new();
    let c = a.or(&da, &b, &db, &mut out);
    assert!(c.is_inverted());
    assert!(!c.contains(&out, 5));
    assert!(c.contains(&out, 10));
    assert!(!c.contains(&out, 15));
    assert!(c.contains(&out, 20));
}

/// De Morgan row I|I: lowered to a raw intersection, result inverted.
/// ¬{0,1,2} ∪ ¬{2,3,4} = ¬{2} — 63 of 64 values set.
#[test]
fn test_bitmap_or_ii() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter_complemented([0, 1, 2].into_iter(), 64, &mut da);
    let mut db = Vec::new();
    let b = Bitmap::from_sorted_iter_complemented([2, 3, 4].into_iter(), 64, &mut db);
    let mut out = Vec::new();
    let c = a.or(&da, &b, &db, &mut out);
    assert!(c.is_inverted());
    assert_eq!(c.len(&out), 63);
    assert!(c.contains(&out, 0));
    assert!(c.contains(&out, 1));
    assert!(!c.contains(&out, 2));
    assert!(c.contains(&out, 3));
    assert!(c.contains(&out, 4));
}

/// `and` short-circuits on degenerate operands: an empty operand yields an
/// empty result without writing `out`; a full operand returns the other
/// side unchanged, its tree bytes copied into `out` (a ∩ full = a).
#[test]
fn test_bitmap_and_with_empty() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter([10, 20].into_iter(), 64, &mut da);
    let b = Bitmap::empty(64);
    let db: Vec<u8> = Vec::new();
    let mut out = Vec::new();
    let c = a.and(&da, &b, &db, &mut out);
    assert!(c.is_empty(&out));

    let full = Bitmap::full(64);
    let full_data: Vec<u8> = Vec::new();
    let mut out2 = Vec::new();
    let c = a.and(&da, &full, &full_data, &mut out2);
    assert_eq!(c.len(&out2), 2);
    assert!(c.contains(&out2, 10));
    assert!(c.contains(&out2, 20));
}

/// `or` against a full operand short-circuits to `full` itself: `out`
/// stays empty, yet `len` reports the full 64 because an inverted
/// bitmap's len needs no stored bytes.
#[test]
fn test_bitmap_or_with_full() {
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter([10, 20].into_iter(), 64, &mut da);
    let b = Bitmap::full(64);
    let db: Vec<u8> = Vec::new();
    let mut out = Vec::new();
    let c = a.or(&da, &b, &db, &mut out);
    assert_eq!(c.len(&out), 64);
}

/// One stored operand serves both operations: the same `b` tree bytes are
/// read as rhs of `and` and of `or` — operands are immutable inputs, each
/// call appends its result's tree bytes to a fresh caller-owned `out`.
#[test]
fn test_bitmap_assign_variants() {
    let mut db = Vec::new();
    let b = Bitmap::from_sorted_iter([2, 3, 4].into_iter(), 64, &mut db);

    // a ∩ b = {2}
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter([0, 1, 2].into_iter(), 64, &mut da);
    let mut out = Vec::new();
    let c = a.and(&da, &b, &db, &mut out);
    assert!(c.contains(&out, 2));
    assert!(!c.contains(&out, 0));

    // a ∪ b = {0,1,2,3,4}
    let mut da = Vec::new();
    let a = Bitmap::from_sorted_iter([0, 1, 2].into_iter(), 64, &mut da);
    let mut out = Vec::new();
    let c = a.or(&da, &b, &db, &mut out);
    for v in [0, 1, 2, 3, 4] {
        assert!(c.contains(&out, v), "missing {v}");
    }
}

/// All four `and` inverted-flag combinations on the same logical sets:
/// each row re-encodes `a_vals`/`b_vals` (directly, or as
/// complement-of-complement through the complement value list), and every
/// value in the universe must land in `a_vals ∩ b_vals`.
#[test]
fn test_bitmap_and_exhaustive() {
    let universe = 64u32;
    let a_vals: Vec<u32> = vec![0, 1, 7, 8, 32, 63];
    let b_vals: Vec<u32> = vec![1, 8, 32, 40, 63];
    let a_complement: Vec<u32> = (0..universe).filter(|v| !a_vals.contains(v)).collect();
    let b_complement: Vec<u32> = (0..universe).filter(|v| !b_vals.contains(v)).collect();

    let mut da_nn = Vec::new();
    let a_nn = Bitmap::from_sorted_iter(a_vals.iter().copied(), universe, &mut da_nn);
    let mut db_nn = Vec::new();
    let b_nn = Bitmap::from_sorted_iter(b_vals.iter().copied(), universe, &mut db_nn);

    let mut da_ni = Vec::new();
    let a_ni = Bitmap::from_sorted_iter(a_vals.iter().copied(), universe, &mut da_ni);
    let mut db_ni = Vec::new();
    let b_ni =
        Bitmap::from_sorted_iter_complemented(b_complement.iter().copied(), universe, &mut db_ni);

    let mut da_in = Vec::new();
    let a_in =
        Bitmap::from_sorted_iter_complemented(a_complement.iter().copied(), universe, &mut da_in);
    let mut db_in = Vec::new();
    let b_in = Bitmap::from_sorted_iter(b_vals.iter().copied(), universe, &mut db_in);

    let mut da_ii = Vec::new();
    let a_ii =
        Bitmap::from_sorted_iter_complemented(a_complement.iter().copied(), universe, &mut da_ii);
    let mut db_ii = Vec::new();
    let b_ii =
        Bitmap::from_sorted_iter_complemented(b_complement.iter().copied(), universe, &mut db_ii);

    let representations = [
        (&a_nn, &da_nn, &b_nn, &db_nn, "N&N"),
        (&a_ni, &da_ni, &b_ni, &db_ni, "N&I"),
        (&a_in, &da_in, &b_in, &db_in, "I&N"),
        (&a_ii, &da_ii, &b_ii, &db_ii, "I&I"),
    ];

    for (a, da, b, db, label) in &representations {
        let mut out = Vec::new();
        let c = a.and(da, b, db, &mut out);
        for v in 0..universe {
            let expected = a_vals.contains(&v) && b_vals.contains(&v);
            assert_eq!(c.contains(&out, v), expected, "{label}: value {v}");
        }
    }
}

/// The same four-representation matrix for `or`: every value in the
/// universe must land in `a_vals ∪ b_vals`, whichever way each operand is
/// stored.
#[test]
fn test_bitmap_or_exhaustive() {
    let universe = 64u32;
    let a_vals: Vec<u32> = vec![0, 1, 7, 8, 32, 63];
    let b_vals: Vec<u32> = vec![1, 8, 32, 40, 63];
    let a_complement: Vec<u32> = (0..universe).filter(|v| !a_vals.contains(v)).collect();
    let b_complement: Vec<u32> = (0..universe).filter(|v| !b_vals.contains(v)).collect();

    let mut da_nn = Vec::new();
    let a_nn = Bitmap::from_sorted_iter(a_vals.iter().copied(), universe, &mut da_nn);
    let mut db_nn = Vec::new();
    let b_nn = Bitmap::from_sorted_iter(b_vals.iter().copied(), universe, &mut db_nn);

    let mut da_ni = Vec::new();
    let a_ni = Bitmap::from_sorted_iter(a_vals.iter().copied(), universe, &mut da_ni);
    let mut db_ni = Vec::new();
    let b_ni =
        Bitmap::from_sorted_iter_complemented(b_complement.iter().copied(), universe, &mut db_ni);

    let mut da_in = Vec::new();
    let a_in =
        Bitmap::from_sorted_iter_complemented(a_complement.iter().copied(), universe, &mut da_in);
    let mut db_in = Vec::new();
    let b_in = Bitmap::from_sorted_iter(b_vals.iter().copied(), universe, &mut db_in);

    let mut da_ii = Vec::new();
    let a_ii =
        Bitmap::from_sorted_iter_complemented(a_complement.iter().copied(), universe, &mut da_ii);
    let mut db_ii = Vec::new();
    let b_ii =
        Bitmap::from_sorted_iter_complemented(b_complement.iter().copied(), universe, &mut db_ii);

    let representations = [
        (&a_nn, &da_nn, &b_nn, &db_nn, "N|N"),
        (&a_ni, &da_ni, &b_ni, &db_ni, "N|I"),
        (&a_in, &da_in, &b_in, &db_in, "I|N"),
        (&a_ii, &da_ii, &b_ii, &db_ii, "I|I"),
    ];

    for (a, da, b, db, label) in &representations {
        let mut out = Vec::new();
        let c = a.or(da, b, db, &mut out);
        for v in 0..universe {
            let expected = a_vals.contains(&v) || b_vals.contains(&v);
            assert_eq!(c.contains(&out, v), expected, "{label}: value {v}");
        }
    }
}

/// `and_not` (self ∩ ¬other) through the `and` dispatch: directly stored
/// rhs, complement-stored rhs (subtracting it keeps its cleared bits),
/// full \ N = ¬N, the identities a \ empty = a and a \ full = empty, and
/// a double `complement()` round-tripping to the original set.
#[test]
fn test_bitmap_and_not_all_flag_combinations() {
    let mut da = Vec::new();
    let mut db = Vec::new();
    let a = Bitmap::from_sorted_iter([1, 5, 10, 20].into_iter(), 64, &mut da);
    let b = Bitmap::from_sorted_iter([5, 20, 40].into_iter(), 64, &mut db);

    // N \ N
    let mut out = Vec::new();
    let c = a.and_not(&da, &b, &db, &mut out);
    assert_eq!(c.iter(&out).collect::<Vec<_>>(), vec![1, 10]);

    // N \ I (b complemented: {5,20,40} are the CLEAR bits)
    let mut dbi = Vec::new();
    let bi = Bitmap::from_sorted_iter_complemented([5, 20, 40].into_iter(), 64, &mut dbi);
    let mut out = Vec::new();
    let c = a.and_not(&da, &bi, &dbi, &mut out);
    assert_eq!(c.iter(&out).collect::<Vec<_>>(), vec![5, 20]);

    // full \ N = complement of N
    let full = Bitmap::full(64);
    let mut out = Vec::new();
    let c = full.and_not(&[], &b, &db, &mut out);
    assert_eq!(c.len(&out), 61);
    assert!(!c.contains(&out, 5) && !c.contains(&out, 20) && !c.contains(&out, 40));
    assert!(c.contains(&out, 0) && c.contains(&out, 63));

    // A \ empty = A; A \ full = empty
    let empty = Bitmap::empty(64);
    let mut out = Vec::new();
    let c = a.and_not(&da, &empty, &[], &mut out);
    assert_eq!(c.iter(&out).collect::<Vec<_>>(), vec![1, 5, 10, 20]);
    let mut out = Vec::new();
    let c = a.and_not(&da, &full, &[], &mut out);
    assert!(c.is_empty(&out));

    // complement round-trips
    assert_eq!(
        a.complement().complement().iter(&da).collect::<Vec<_>>(),
        a.iter(&da).collect::<Vec<_>>()
    );
}

// ── union_many ────────────────────────────────────────────────────

/// Bitmaps of every shape over `universe`: empty, full, inverted, sparse,
/// dense, a single value and a range, drawn from a fixed-seed generator so
/// the shapes overlap in varied ways. `normal_only` keeps to the directly
/// stored shapes.
fn union_inputs(universe: u32, count: usize, normal_only: bool) -> Vec<(Bitmap, Vec<u8>)> {
    let mut state = 0x9e37_79b9_7f4a_7c15u64 ^ count as u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let shapes: &[u8] = if normal_only {
        &[0, 3, 4, 5]
    } else {
        &[0, 1, 2, 3, 4, 5, 6]
    };
    let mut inputs = Vec::with_capacity(count);
    for i in 0..count {
        let mut data = Vec::new();
        let bitmap = match shapes[i % shapes.len()] {
            0 => Bitmap::empty(universe),
            1 => Bitmap::full(universe),
            2 => {
                let missing = (0..universe).filter(|_| next() % 4 == 0);
                Bitmap::from_sorted_iter_complemented(missing, universe, &mut data)
            }
            3 => {
                let sparse = (0..universe).filter(|_| next() % 97 == 0);
                Bitmap::from_sorted_iter(sparse, universe, &mut data)
            }
            4 => {
                let dense = (0..universe).filter(|_| next() % 3 != 0);
                Bitmap::from_sorted_iter(dense, universe, &mut data)
            }
            5 => {
                let one = (next() % universe as u64) as u32;
                Bitmap::from_sorted_iter(std::iter::once(one), universe, &mut data)
            }
            _ => {
                let lo = (next() % universe as u64) as u32;
                let hi = lo + (next() % (universe - lo) as u64) as u32;
                Bitmap::from_range(lo..hi, universe, &mut data)
            }
        };
        inputs.push((bitmap, data));
    }
    inputs
}

/// The fold of `or` over `inputs`, the reference `union_many` must match.
fn fold_or(universe: u32, inputs: &[(Bitmap, Vec<u8>)]) -> (Bitmap, Vec<u8>) {
    let mut acc = (Bitmap::empty(universe), Vec::new());
    for (bitmap, data) in inputs {
        let mut out = Vec::new();
        let desc = acc.0.or(&acc.1, bitmap, data, &mut out);
        acc = (desc, out);
    }
    acc
}

#[test]
fn test_union_many_is_the_fold_of_or() {
    // A single leaf, a single full leaf, a tree short of a power of eight,
    // and a deep one.
    for universe in [1u32, 8, 500, 5_000] {
        for count in [0usize, 1, 2, 3, 8, 9, 64, 65] {
            for normal_only in [false, true] {
                let inputs = union_inputs(universe, count, normal_only);
                let parts: Vec<(Bitmap, &[u8])> =
                    inputs.iter().map(|(b, d)| (*b, d.as_slice())).collect();
                let mut out = Vec::new();
                let union = Bitmap::union_many(universe, &parts, &mut out);
                let (fold, fold_data) = fold_or(universe, &inputs);
                let case =
                    format!("universe {universe}, {count} inputs, normal only: {normal_only}");
                assert_eq!(union.len(&out), fold.len(&fold_data), "{case}");
                assert_eq!(
                    union.iter(&out).collect::<Vec<_>>(),
                    fold.iter(&fold_data).collect::<Vec<_>>(),
                    "{case}"
                );
                if normal_only {
                    assert!(!union.is_inverted(), "{case}");
                    assert_eq!(out, fold_data, "{case}");
                }
            }
        }
    }
}

#[test]
fn test_union_many_with_one_inverted_part_is_its_set() {
    let universe = 300;
    let mut data = Vec::new();
    let holes =
        Bitmap::from_sorted_iter_complemented([3, 70, 299].into_iter(), universe, &mut data);
    let mut out = Vec::new();
    let union = Bitmap::union_many(universe, &[(holes, &data)], &mut out);
    assert!(union.is_inverted());
    assert_eq!(out, data);
    assert_eq!(union.len(&out), u64::from(universe) - 3);
}

proptest! {
    #[test]
    fn prop_union_many_is_the_fold_of_or(
        sets in prop::collection::vec(
            (prop::collection::btree_set(0u32..2_000, 0..200), any::<bool>()),
            0..20,
        ),
    ) {
        let universe = 2_000;
        let mut inputs = Vec::new();
        for (values, invert) in &sets {
            let mut data = Vec::new();
            let bitmap = if *invert {
                Bitmap::from_sorted_iter_complemented(values.iter().copied(), universe, &mut data)
            } else {
                Bitmap::from_sorted_iter(values.iter().copied(), universe, &mut data)
            };
            inputs.push((bitmap, data));
        }
        let parts: Vec<(Bitmap, &[u8])> = inputs.iter().map(|(b, d)| (*b, d.as_slice())).collect();
        let mut out = Vec::new();
        let union = Bitmap::union_many(universe, &parts, &mut out);
        let (fold, fold_data) = fold_or(universe, &inputs);
        prop_assert_eq!(
            union.iter(&out).collect::<Vec<_>>(),
            fold.iter(&fold_data).collect::<Vec<_>>()
        );
    }
}

// ── and_range_counts ──────────────────────────────────────────────

/// Position ranges of every kind `and_range_counts` takes over `universe`:
/// none, the whole universe, one position, a partition into uneven buckets
/// with empty ones and edges inside leaf bytes, ranges with gaps between
/// them, and ranges reaching past the universe.
fn count_ranges(universe: u32) -> Vec<Vec<(u32, u32)>> {
    let mut state = 0x2545_f491_4f6c_dd1du64 ^ universe as u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut edges: Vec<u32> = (0..26)
        .map(|_| (next() % (universe as u64 + 6)) as u32)
        .collect();
    edges.push(0);
    edges.push(universe);
    edges.push(universe);
    edges.sort_unstable();
    let partition = edges.windows(2).map(|w| (w[0], w[1])).collect();
    let gaps = edges.chunks_exact(2).map(|w| (w[0], w[1])).collect();
    let middle = universe / 3;
    vec![
        Vec::new(),
        vec![(0, universe)],
        vec![(middle, middle + 1)],
        vec![(3, universe + 7)],
        partition,
        gaps,
    ]
}

/// The reference: `and` per value, then `range_cardinality` per range.
fn and_then_count(
    scope: &(Bitmap, Vec<u8>),
    values: &[(Bitmap, Vec<u8>)],
    ranges: &[(u32, u32)],
) -> Vec<u64> {
    let mut counts = Vec::with_capacity(values.len() * ranges.len());
    for (value, data) in values {
        let mut out = Vec::new();
        let both = value.and(data, &scope.0, &scope.1, &mut out);
        for &(start, end) in ranges {
            counts.push(both.range_cardinality(&out, start..end));
        }
    }
    counts
}

fn counts_of(
    scope: &(Bitmap, Vec<u8>),
    values: &[(Bitmap, Vec<u8>)],
    ranges: &[(u32, u32)],
) -> Vec<u64> {
    let parts: Vec<(Bitmap, &[u8])> = values.iter().map(|(b, d)| (*b, d.as_slice())).collect();
    scope.0.and_range_counts(&scope.1, &parts, ranges)
}

#[test]
fn test_and_range_counts_is_and_then_count() {
    // A single leaf, a single full leaf, a root of height 2, a tree short of
    // a power of eight, a deeper one, and one of six levels.
    for universe in [1u32, 8, 50, 500, 5_000, 70_000] {
        // Every shape of scope: empty, full, inverted, sparse, dense, one
        // value, a range (inverted when it covers most of the universe).
        let scopes = union_inputs(universe, 7, false);
        for count in [1usize, 2, 7, 300] {
            for normal_only in [false, true] {
                let values = union_inputs(universe, count, normal_only);
                for scope in &scopes {
                    for ranges in count_ranges(universe) {
                        assert_eq!(
                            counts_of(scope, &values, &ranges),
                            and_then_count(scope, &values, &ranges),
                            "universe {universe}, {count} values, normal only: {normal_only}, \
                             scope inverted: {}, ranges {ranges:?}",
                            scope.0.is_inverted()
                        );
                    }
                }
            }
        }
    }
}

/// Values that share positions, as the values of a multi-valued field do,
/// under scopes in both forms.
#[test]
fn test_and_range_counts_overlapping_values() {
    let universe = 4_000;
    let mut values = Vec::new();
    for step in [2u32, 3, 5, 7, 64, 512] {
        let mut data = Vec::new();
        let bitmap =
            Bitmap::from_sorted_iter((0..universe).step_by(step as usize), universe, &mut data);
        values.push((bitmap, data));
        let mut data = Vec::new();
        let bitmap = Bitmap::from_sorted_iter_complemented(
            (1..universe).step_by(step as usize),
            universe,
            &mut data,
        );
        values.push((bitmap, data));
    }
    let mut data = Vec::new();
    let sparse =
        Bitmap::from_sorted_iter((0..universe).filter(|p| p % 11 < 4), universe, &mut data);
    let sparse = (sparse, data);
    let mut data = Vec::new();
    let holes =
        Bitmap::from_sorted_iter_complemented((0..universe).step_by(13), universe, &mut data);
    let holes = (holes, data);
    for scope in [&sparse, &holes] {
        for ranges in count_ranges(universe) {
            assert_eq!(
                counts_of(scope, &values, &ranges),
                and_then_count(scope, &values, &ranges),
                "scope inverted: {}, ranges {ranges:?}",
                scope.0.is_inverted()
            );
        }
    }
}

/// Universe sizes are checked as `and` checks them: an empty or full
/// operand short-circuits without a check, two stored trees must match.
#[test]
fn test_and_range_counts_universe_checks() {
    let mut scope_data = Vec::new();
    let scope = Bitmap::from_sorted_iter([1, 50].into_iter(), 100, &mut scope_data);
    let mut value_data = Vec::new();
    let value = Bitmap::from_sorted_iter([1, 150].into_iter(), 200, &mut value_data);
    let empty = Bitmap::empty(200);
    let full = Bitmap::full(200);
    let counts = scope.and_range_counts(&scope_data, &[(empty, &[]), (full, &[])], &[(0, 100)]);
    assert_eq!(counts, vec![0, 2]);
    // `and` checks before any range is counted, so no range is needed.
    for ranges in [&[(0, 100)][..], &[]] {
        let mismatch = std::panic::catch_unwind(|| {
            scope.and_range_counts(&scope_data, &[(value, &value_data)], ranges)
        });
        assert!(mismatch.is_err());
    }
}

proptest! {
    #[test]
    fn prop_and_range_counts_is_and_then_count(
        scope in (prop::collection::btree_set(0u32..3_000, 0..400), any::<bool>()),
        sets in prop::collection::vec(
            (prop::collection::btree_set(0u32..3_000, 0..300), any::<bool>()),
            0..24,
        ),
        mut edges in prop::collection::vec(0u32..3_010, 0..40),
        contiguous in any::<bool>(),
    ) {
        let universe = 3_000;
        let build = |values: &std::collections::BTreeSet<u32>, invert: bool| {
            let mut data = Vec::new();
            let bitmap = if invert {
                Bitmap::from_sorted_iter_complemented(values.iter().copied(), universe, &mut data)
            } else {
                Bitmap::from_sorted_iter(values.iter().copied(), universe, &mut data)
            };
            (bitmap, data)
        };
        let scope = build(&scope.0, scope.1);
        let values: Vec<_> = sets.iter().map(|(set, invert)| build(set, *invert)).collect();
        edges.sort_unstable();
        let ranges: Vec<(u32, u32)> = if contiguous {
            edges.windows(2).map(|w| (w[0], w[1])).collect()
        } else {
            edges.chunks_exact(2).map(|w| (w[0], w[1])).collect()
        };
        prop_assert_eq!(
            counts_of(&scope, &values, &ranges),
            and_then_count(&scope, &values, &ranges)
        );
    }
}

// ── union_range_counts ────────────────────────────────────────────

/// Per range, the positions of the fold of `or` over `inputs`: the
/// reference `union_range_counts` must match.
fn union_counts_reference(
    universe: u32,
    inputs: &[(Bitmap, Vec<u8>)],
    ranges: &[(u32, u32)],
) -> Vec<u64> {
    let (fold, fold_data) = fold_or(universe, inputs);
    let mut counts = vec![0u64; ranges.len()];
    for value in fold.iter(&fold_data) {
        for (r, &(start, end)) in ranges.iter().enumerate() {
            if (start..end).contains(&value) {
                counts[r] += 1;
            }
        }
    }
    counts
}

#[test]
fn test_union_range_counts_is_union_then_count() {
    for universe in [1u32, 8, 500, 5_000] {
        for count in [0usize, 1, 2, 3, 8, 9, 64, 65] {
            for normal_only in [false, true] {
                let inputs = union_inputs(universe, count, normal_only);
                let parts: Vec<(Bitmap, &[u8])> =
                    inputs.iter().map(|(b, d)| (*b, d.as_slice())).collect();
                for ranges in count_ranges(universe) {
                    let case = format!(
                        "universe {universe}, {count} inputs, normal only: {normal_only}, ranges {ranges:?}"
                    );
                    let expected = union_counts_reference(universe, &inputs, &ranges);
                    assert_eq!(
                        Bitmap::union_range_counts(&parts, &ranges),
                        expected,
                        "{case}"
                    );
                    if normal_only {
                        // Both ways of counting the normal parts' union: the
                        // dense leaves and, with no universe small enough
                        // for them, the union built and counted.
                        let raw: Vec<(crate::RawBitmap, &[u8])> = inputs
                            .iter()
                            .map(|(b, d)| (b.inner(), d.as_slice()))
                            .collect();
                        for dense_max in [0, u32::MAX] {
                            assert_eq!(
                                crate::RawBitmap::union_range_counts_within(
                                    &raw, &ranges, dense_max
                                ),
                                expected,
                                "{case}, dense up to {dense_max}"
                            );
                        }
                    }
                }
            }
        }
    }
}

proptest! {
    #[test]
    fn prop_union_range_counts_is_union_then_count(
        sets in prop::collection::vec(
            (prop::collection::btree_set(0u32..2_000, 0..200), any::<bool>()),
            0..20,
        ),
        cuts in prop::collection::btree_set(0u32..2_100, 0..12),
    ) {
        let universe = 2_000;
        let mut inputs = Vec::new();
        for (values, invert) in &sets {
            let mut data = Vec::new();
            let bitmap = if *invert {
                Bitmap::from_sorted_iter_complemented(values.iter().copied(), universe, &mut data)
            } else {
                Bitmap::from_sorted_iter(values.iter().copied(), universe, &mut data)
            };
            inputs.push((bitmap, data));
        }
        let parts: Vec<(Bitmap, &[u8])> = inputs.iter().map(|(b, d)| (*b, d.as_slice())).collect();
        // Consecutive cuts are the ranges, every other one a gap.
        let cuts: Vec<u32> = cuts.into_iter().collect();
        let mut ranges = Vec::new();
        for pair in cuts.chunks(2) {
            if let [start, end] = pair {
                ranges.push((*start, *end));
            }
        }
        prop_assert_eq!(
            Bitmap::union_range_counts(&parts, &ranges),
            union_counts_reference(universe, &inputs, &ranges)
        );
    }
}
