//! The slots of a call's part: the grid `[origin + k·step, ...)` clipped to
//! the part.

use std::collections::{BTreeMap, HashMap};

use super::{Slots, shown};

/// The bounds of every slot, and the slot of each second of the part.
fn layout(slots: &Slots) -> (Vec<(u32, u32)>, Vec<Option<usize>>) {
    let mut bounds = Vec::new();
    for i in 0..slots.len() {
        bounds.push(slots.bounds(i));
    }
    let mut of = Vec::new();
    for s in slots.part.start.saturating_sub(1)..slots.part.end + 1 {
        of.push(slots.of_second(s));
    }
    (bounds, of)
}

/// A part, a step and an origin; the bounds of each slot and the slot of
/// each second from one before the part to one after.
type Case = ((u32, u32), u32, i64, Vec<(u32, u32)>, Vec<Option<usize>>);

#[test]
fn slots_are_the_grid_clipped_to_the_part() {
    // (part, step, origin) -> bounds; the slot of each second from one
    // before the part to one after.
    let cases: BTreeMap<&str, Case> = BTreeMap::from([
        (
            "aligned",
            (
                (100, 106),
                3,
                0,
                vec![(100, 102), (102, 105), (105, 106)],
                vec![
                    None,
                    Some(0),
                    Some(0),
                    Some(1),
                    Some(1),
                    Some(1),
                    Some(2),
                    None,
                ],
            ),
        ),
        (
            "origin after the part",
            (
                (10, 14),
                4,
                1_000,
                vec![(10, 12), (12, 14)],
                vec![None, Some(0), Some(0), Some(1), Some(1), None],
            ),
        ),
        (
            "negative origin",
            (
                (5, 8),
                10,
                -3,
                vec![(5, 7), (7, 8)],
                vec![None, Some(0), Some(0), Some(1), None],
            ),
        ),
        (
            "one slot wider than the part",
            (
                (50, 53),
                3600,
                0,
                vec![(50, 53)],
                vec![None, Some(0), Some(0), Some(0), None],
            ),
        ),
        (
            "step of a second",
            (
                (7, 9),
                1,
                0,
                vec![(7, 8), (8, 9)],
                vec![None, Some(0), Some(1), None],
            ),
        ),
        ("empty part", ((9, 9), 5, 0, vec![], vec![None, None])),
    ]);
    for (name, ((start, end), step, origin, bounds, of)) in cases {
        let slots = Slots::new(start..end, step, origin);
        assert_eq!(layout(&slots), (bounds, of), "{name}");
    }
}

#[test]
fn a_range_of_seconds_covers_the_slots_that_hold_them() {
    let slots = Slots::new(100..120, 5, 0);
    let cases: BTreeMap<&str, ((u32, u32), std::ops::Range<usize>)> = BTreeMap::from([
        ("inside one slot", ((101, 103), 0..1)),
        ("across slots", ((104, 111), 0..3)),
        ("from before the part", ((10, 106), 0..2)),
        ("to after the part", ((117, 500), 3..4)),
        ("the whole part and more", ((0, u32::MAX), 0..4)),
        ("before the part", ((10, 99), 0..0)),
        ("after the part", ((120, 130), 0..0)),
    ]);
    for (name, ((lo, hi), expected)) in cases {
        assert_eq!(slots.covering(lo, hi), expected, "{name}");
    }
}

/// A value longer than 256 bytes is shown cut at a character boundary and
/// keeps its count; values sharing a shown text are one, counted together
/// and cut when any of them was.
/// Values and their counts; what is shown of them: per text, the count and
/// whether it was cut.
type Shown = (Vec<(String, u64)>, Vec<(String, (u64, bool))>);

#[test]
fn long_values_are_cut_and_values_sharing_a_cut_text_are_one() {
    let a = "a".repeat(256);
    // 255 bytes, then a two-byte character across the boundary.
    let e = format!("{}é", "e".repeat(255));
    let cases: BTreeMap<&str, Shown> = BTreeMap::from([
        (
            "short values",
            (
                vec![("x".to_string(), 1), ("y".to_string(), 2)],
                vec![("x".to_string(), (1, false)), ("y".to_string(), (2, false))],
            ),
        ),
        (
            "256 bytes is not cut",
            (vec![(a.clone(), 3)], vec![(a.clone(), (3, false))]),
        ),
        (
            "one long value keeps its count",
            (vec![(format!("{a}b"), 4)], vec![(a.clone(), (4, true))]),
        ),
        (
            "two long values sharing a cut text are one",
            (
                vec![(format!("{a}b"), 4), (format!("{a}c"), 5)],
                vec![(a.clone(), (9, true))],
            ),
        ),
        (
            "a value equal to the cut text of a longer one",
            (
                vec![(a.clone(), 1), (format!("{a}c"), 5)],
                vec![(a.clone(), (6, true))],
            ),
        ),
        (
            "cut at a character boundary",
            (vec![(e.clone(), 7)], vec![("e".repeat(255), (7, true))]),
        ),
    ]);
    for (name, (values, expected)) in cases {
        let got: BTreeMap<String, (u64, bool)> =
            shown(HashMap::from_iter(values), |into, n| *into += n)
                .into_iter()
                .collect();
        assert_eq!(got, BTreeMap::from_iter(expected), "{name}");
    }
}
