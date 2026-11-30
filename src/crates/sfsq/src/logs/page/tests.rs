//! Unit tests for the logs step-2 page pieces that are testable at the
//! value level (the parent `page` module): the `PageShard` merge/fold
//! (reduce), `finalize_page` (root), and the `beyond_boundary`
//! early-termination check. Fixtures are plain `Cursor` values — one
//! `file_seq`/`part` throughout, so timestamp order alone decides cursor
//! order; no WAL/SFST bytes are read.
//!
//! Pins:
//!
//! - `PageShard::merge` pools candidates, re-orders them
//!   closest-to-anchor first, truncates to the nearest `bound`, and ORs
//!   `has_opposite`; `finalize_page` takes the nearest `limit` as the
//!   page (newest-first in both directions) and derives the has-more
//!   flags: one candidate beyond the page -> more rows in `direction`,
//!   `has_opposite` -> more on the other side.
//! - `merge_into` matches `merge`: folding shards one at a time
//!   (pairwise and across three) equals the all-at-once merge, in both
//!   directions, bounded or not — what lets the running page fold sources
//!   one at a time, in any order, instead of pooling them.
//! - `beyond_boundary` skips a candidate file only when its entire
//!   second-granular range lies strictly beyond the page boundary
//!   (backward: strictly older; forward: strictly newer) — the
//!   second→nanosecond gap can never skip a file that could contribute.
//! - `beyond_anchor` holds only when a file's entire second-granular range
//!   is strictly on the far side of the anchor's instant.
//!
//! - `from_ascending_positions` (the SFST path) gives the same shard as
//!   `from_cursors` over every cursor of the file, for any anchor,
//!   direction and bound.
//!
//! Not pinned here: `PageShard::evaluate` (needs a real SFST reader),
//! the fetch (`PageFetch`) and the running page;
//! whole queries over real files, anchored in both directions, are
//! checked against a full evaluation in `engine/tests.rs`.
use super::*;
// Explicit (not via the `use super::*` glob) so the tests don't depend on
// `page.rs` happening to import these.
use crate::logs::cursor::{NS_PER_S, Part};

/// Fixed-identity cursor (`file_seq` 1, `Part::Indexed(0)`, `position =
/// ts as u32`): within these fixtures only the timestamp distinguishes
/// cursors.
fn cursor_at(ts: i64) -> Cursor {
    Cursor {
        timestamp_ns: ts,
        file_seq: 1,
        part: Part::Indexed(0),
        position: ts as u32,
    }
}

/// Timestamp projection the assertions compare against expected orders.
fn timestamps(cursors: &[Cursor]) -> Vec<i64> {
    cursors.iter().map(|c| c.timestamp_ns).collect()
}

#[test]
fn page_merge_backward_keeps_nearest_and_finalize_flags_more() {
    // Backward path pinned end-to-end: `merge` keeps the candidates
    // nearest the anchor (newest first), truncated to `bound`, and ORs
    // `has_opposite`; `finalize_page` takes the nearest `limit` as the
    // page, reading the extra candidate as `has_older` and `has_opposite`
    // as `has_newer`. `bound = limit + 1` mirrors the `page_bound`
    // `paginate` itself passes.
    let a = PageShard {
        cursors: vec![cursor_at(50), cursor_at(20)],
        has_opposite: false,
    };
    let b = PageShard {
        cursors: vec![cursor_at(40), cursor_at(30), cursor_at(10)],
        has_opposite: true,
    };

    let merged = PageShard::merge(vec![a, b], Direction::Backward, Some(3));
    assert_eq!(timestamps(&merged.cursors), vec![50, 40, 30]);
    assert!(merged.has_opposite);

    let selected = finalize_page(merged, Direction::Backward, 2);
    // Page is newest-first; backward is already in that order.
    assert_eq!(timestamps(&selected.cursors), vec![50, 40]);
    assert!(
        selected.has_older,
        "a 3rd candidate (30) lies beyond the page"
    );
    assert!(
        selected.has_newer,
        "has_opposite -> rows newer than the anchor"
    );
}

#[test]
fn page_merge_into_matches_merge_pairwise() {
    // Pins the equivalence `merge_into`'s contract claims: folding one
    // shard into another must equal the all-at-once merge of the same
    // two (same per-step re-order + bound), in both directions and
    // bounded or not.
    let shards = || {
        (
            PageShard {
                cursors: vec![cursor_at(50), cursor_at(20)],
                has_opposite: false,
            },
            PageShard {
                cursors: vec![cursor_at(40), cursor_at(30), cursor_at(10)],
                has_opposite: true,
            },
        )
    };

    for direction in [Direction::Backward, Direction::Forward] {
        for bound in [Some(3), None] {
            let (mut folded, b) = shards();
            folded.merge_into(b, direction, bound);

            let (a2, b2) = shards();
            let merged = PageShard::merge(vec![a2, b2], direction, bound);

            let ctx = format!("{direction:?} bound={bound:?}");
            assert_eq!(
                timestamps(&folded.cursors),
                timestamps(&merged.cursors),
                "{ctx}"
            );
            assert_eq!(folded.has_opposite, merged.has_opposite, "{ctx}");
        }
    }
}

#[test]
fn page_merge_into_multi_fold_matches_merge() {
    // `paginate` folds every source's shard through `merge_into`, bounded
    // at each step; that must equal the all-at-once merge of all shards.
    // The per-step bound can't change the outcome: a candidate truncated
    // at one fold is already beaten by `bound` nearer candidates the
    // final merge keeps ahead of it.
    let shards = || {
        [
            PageShard {
                cursors: vec![cursor_at(50), cursor_at(15)],
                has_opposite: false,
            },
            PageShard {
                cursors: vec![cursor_at(40), cursor_at(30)],
                has_opposite: true,
            },
            PageShard {
                cursors: vec![cursor_at(45), cursor_at(20), cursor_at(10)],
                has_opposite: false,
            },
        ]
    };

    for direction in [Direction::Backward, Direction::Forward] {
        let bound = Some(3);
        let mut folded = PageShard::default();
        for shard in shards() {
            folded.merge_into(shard, direction, bound);
        }
        let merged = PageShard::merge(Vec::from(shards()), direction, bound);

        assert_eq!(
            timestamps(&folded.cursors),
            timestamps(&merged.cursors),
            "{direction:?}"
        );
        assert_eq!(folded.has_opposite, merged.has_opposite, "{direction:?}");
    }
}

#[test]
fn page_merge_forward_orders_oldest_first_and_outputs_newest_first() {
    // Forward mirror of the backward test: closest-to-anchor is the
    // smallest (oldest) cursor, so `merge`'s output is oldest-first and
    // `finalize_page` reverses the page to newest-first, swapping the
    // flag sides (extra candidate -> `has_newer`, `has_opposite` ->
    // `has_older`).
    let a = PageShard {
        cursors: vec![cursor_at(50), cursor_at(20)],
        has_opposite: true,
    };
    let b = PageShard {
        cursors: vec![cursor_at(10), cursor_at(30), cursor_at(40)],
        has_opposite: false,
    };

    let merged = PageShard::merge(vec![a, b], Direction::Forward, Some(3));
    assert_eq!(timestamps(&merged.cursors), vec![10, 20, 30]);
    assert!(merged.has_opposite);

    let selected = finalize_page(merged, Direction::Forward, 2);
    // Nearest 2 are [10, 20] (oldest-first), reversed to newest-first.
    assert_eq!(timestamps(&selected.cursors), vec![20, 10]);
    assert!(
        selected.has_newer,
        "a 3rd candidate (30) lies beyond the page"
    );
    assert!(
        selected.has_older,
        "has_opposite -> rows older than the anchor"
    );
}

#[test]
fn beyond_boundary_backward_skips_strictly_older_files() {
    // Boundary at t = 100s (only its `timestamp_ns` is consulted).
    // Backward looks for cursors *newer* than the boundary, so a
    // second-granular file range is skippable only if its whole range is
    // older — even the newest possible cursor fails to beat it.
    let boundary = cursor_at(100 * NS_PER_S);
    // Ends at 99s → newest possible cursor < 100s → can't beat → skip.
    assert!(beyond_boundary(Direction::Backward, boundary, 0, 99));
    // Ends at 100s → a row inside second 100 can still sit at/past the
    // boundary → keep.
    assert!(!beyond_boundary(Direction::Backward, boundary, 0, 100));
    // Ends at 101s → clearly overlaps → keep.
    assert!(!beyond_boundary(Direction::Backward, boundary, 0, 101));
}

#[test]
fn beyond_boundary_forward_skips_strictly_newer_files() {
    // Boundary at t = 100s. Forward looks for cursors *older* than the
    // boundary, so a second-granular file range is skippable only if its
    // whole range is newer — even the oldest possible cursor must be
    // strictly past it.
    let boundary = cursor_at(100 * NS_PER_S);
    // Starts at 101s → oldest possible cursor > 100s → can't beat → skip.
    assert!(beyond_boundary(Direction::Forward, boundary, 101, u32::MAX));
    // Starts at 100s → its oldest row could sit exactly at the boundary
    // (not strictly newer) → keep.
    assert!(!beyond_boundary(
        Direction::Forward,
        boundary,
        100,
        u32::MAX
    ));
    // Starts at 99s → clearly overlaps → keep.
    assert!(!beyond_boundary(Direction::Forward, boundary, 99, u32::MAX));
}

#[test]
fn beyond_anchor_holds_only_for_files_wholly_on_the_far_side() {
    // Anchor at t = 100s with the smallest tie-break keys, so only its
    // timestamp can place a file wholly on one side.
    let anchor = Cursor {
        timestamp_ns: 100 * NS_PER_S,
        file_seq: 0,
        part: Part::Indexed(0),
        position: 0,
    };
    // Backward's far side is the newer one. Starting at 101s, every
    // cursor is above the anchor.
    assert!(beyond_anchor(Direction::Backward, anchor, 101, 120));
    // Starting at 100s, a row at the anchor's instant is placed by its
    // tie-break keys, which the summary doesn't tell: keep.
    assert!(!beyond_anchor(Direction::Backward, anchor, 100, 120));
    // Straddling the anchor: keep.
    assert!(!beyond_anchor(Direction::Backward, anchor, 90, 120));

    // Forward's far side is the older one. Ending at 99s, every cursor is
    // below 100s.
    assert!(beyond_anchor(Direction::Forward, anchor, 80, 99));
    // Ending at 100s, a row inside second 100 can be above the anchor.
    assert!(!beyond_anchor(Direction::Forward, anchor, 80, 100));
    assert!(!beyond_anchor(Direction::Forward, anchor, 80, 120));
}

/// Deterministic pseudo-random sequence for generated fixtures (an LCG; the
/// crate has no random-number dependency and the cases must be
/// reproducible).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % below
    }
}

#[test]
fn from_ascending_positions_matches_from_cursors() {
    // The SFST path builds only the cursors its result holds; it must
    // give the shard `from_cursors` gives over every cursor of the file.
    const SEQ: u64 = 5;
    const PART: Part = Part::Indexed(2);
    let mut rng = Lcg(7);
    let mut cases = 0;

    for file in 0..60 {
        // Non-decreasing timestamps with runs of ties, as an SFST holds.
        let records = [0, 1, 2, 5, 17, 64][file % 6];
        let mut timestamps = Vec::with_capacity(records);
        let mut ts = 1_000i64;
        for _ in 0..records {
            ts += rng.next(3) as i64;
            timestamps.push(ts);
        }
        // A subset of the positions matches, from none to all.
        let keep = rng.next(4);
        let matched: Vec<u32> = (0..records as u32)
            .filter(|_| keep == 3 || rng.next(4) < keep + 1)
            .collect();
        let cursor_of = |position: u32| Cursor {
            timestamp_ns: timestamps[position as usize],
            file_seq: SEQ,
            part: PART,
            position,
        };

        // Below, inside, equal to and above the file's cursors, and
        // anchors tying on the timestamp but differing on `file_seq`,
        // `part` or `position`.
        let mut anchors = vec![
            None,
            Some(Cursor {
                timestamp_ns: 0,
                file_seq: SEQ,
                part: PART,
                position: 0,
            }),
            Some(Cursor {
                timestamp_ns: i64::MAX,
                file_seq: SEQ,
                part: PART,
                position: 0,
            }),
        ];
        for position in 0..records as u32 {
            let c = cursor_of(position);
            anchors.push(Some(c));
            anchors.push(Some(Cursor {
                timestamp_ns: c.timestamp_ns - 1,
                ..c
            }));
            anchors.push(Some(Cursor {
                timestamp_ns: c.timestamp_ns + 1,
                ..c
            }));
            for file_seq in [SEQ - 1, SEQ + 1] {
                anchors.push(Some(Cursor { file_seq, ..c }));
            }
            for part in [Part::Indexed(1), Part::Indexed(3), Part::Tail] {
                anchors.push(Some(Cursor { part, ..c }));
            }
            for position in [c.position.wrapping_sub(1), c.position + 1, u32::MAX] {
                anchors.push(Some(Cursor { position, ..c }));
            }
        }

        let all = matched.len();
        let bounds = [
            None,
            Some(0),
            Some(1),
            Some(2),
            Some(3),
            Some(all),
            Some(all + 7),
        ];
        for anchor in &anchors {
            for direction in [Direction::Backward, Direction::Forward] {
                for bound in bounds {
                    let ascending: Vec<Cursor> = matched.iter().map(|&p| cursor_of(p)).collect();
                    let old = PageShard::from_cursors(ascending, direction, *anchor, bound);
                    let new = PageShard::from_ascending_positions(
                        &matched,
                        |p| Ok(cursor_of(p)),
                        direction,
                        *anchor,
                        bound,
                    )
                    .expect("every matched position has a timestamp");

                    let ctx =
                        format!("{matched:?} {timestamps:?} {anchor:?} {direction:?} {bound:?}");
                    assert_eq!(new.cursors, old.cursors, "{ctx}");
                    assert_eq!(new.has_opposite, old.has_opposite, "{ctx}");
                    cases += 1;
                }
            }
        }
    }
    // Guards against a generator change that leaves the loops empty.
    assert!(cases > 10_000, "{cases} cases");
}

#[test]
fn from_ascending_positions_reports_a_missing_timestamp_it_reads() {
    // A corrupt file whose matched position has no timestamp fails the
    // shard rather than producing a bogus cursor.
    let err = PageShard::from_ascending_positions(
        &[0, 1, 2],
        |position| Err(sfst::Error::CorruptIndex(format!("position {position}"))),
        Direction::Backward,
        None,
        Some(1),
    );
    assert!(matches!(err, Err(sfst::Error::CorruptIndex(_))));
}
