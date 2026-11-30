//! Unit tests for the logs step-1 aggregate (the parent `aggregate`
//! module): the per-file facet-field eligibility filter and the
//! `LogsShard` merge monoid.
//!
//! Pins:
//!
//! - `eligible_facet_fields` — explicit selections go through the same
//!   eligibility rule (present in the file's table, not high-card; no
//!   numeric cap), so a requested mid-card field survives while
//!   high-card fields — which would make `facets()` error — and
//!   unknown fields (no entry) are dropped.
//! - `LogsShard::merge` — `matched` sums; a facet is dropped when its
//!   field is high-card in any shard, keeping the facet set consistent
//!   with the offerable `available_fields`; and the default shard is
//!   the monoid identity: an empty fold stays empty and defaults
//!   interspersed among real shards change nothing (`engine::run` folds
//!   a failed source's default shard into the merge).
//! - `StatsAcc` — adding the shards in any order, each with its source
//!   index, gives `LogsShard::merge` of them in source order, including
//!   the field table's lowest-index tier rule and a facet cap applied to
//!   the complete sums only; and accumulators fed any partition of the
//!   shards (empty parts included), merged in any order, give the same.
use super::*;

#[test]
fn eligible_facet_fields_honors_explicit_request() {
    // No special case for an explicit ask: the same rule keeps a
    // mid-card field.
    let fields: sfst::FieldTable = vec![sfst::FieldEntry {
        name: "noisy".into(),
        cardinality: 500,
        tier: sfst::FieldTier::Mid,
    }]
    .into();
    let picked = eligible_facet_fields(&["noisy".to_string()], &fields);
    assert_eq!(picked, vec!["noisy".to_string()]);
}

#[test]
fn eligible_facet_fields_drops_high_card_and_unknown() {
    let fields: sfst::FieldTable = vec![
        sfst::FieldEntry {
            name: "trace_id".into(),
            cardinality: 50_000,
            tier: sfst::FieldTier::High,
        },
        sfst::FieldEntry {
            name: "service".into(),
            cardinality: 5,
            tier: sfst::FieldTier::Low,
        },
    ]
    .into();
    let picked = eligible_facet_fields(
        &[
            "trace_id".to_string(),
            "service".to_string(),
            "ghost".to_string(),
        ],
        &fields,
    );
    assert_eq!(picked, vec!["service".to_string()]);
}

#[test]
fn merge_sums_matched_and_drops_facet_high_card_in_any_shard() {
    // Shard B has `level` High and no facet for it; the merged table
    // marks the field high-card (high in any shard wins), so A's facet
    // is dropped — offering it would contradict the high-card-free
    // `available_fields` the result advertises.
    let shard_a = LogsShard {
        matched: 3,
        facets: vec![sfst::FacetResult {
            field: "level".into(),
            values: vec![("info".into(), 3)],
        }],
        timeline: None,
        fields: vec![sfst::FieldEntry {
            name: "level".into(),
            cardinality: 3,
            tier: sfst::FieldTier::Low,
        }]
        .into(),
    };
    let shard_b = LogsShard {
        matched: 2,
        facets: Vec::new(),
        timeline: None,
        fields: vec![sfst::FieldEntry {
            name: "level".into(),
            cardinality: 50_000,
            tier: sfst::FieldTier::High,
        }]
        .into(),
    };

    let merged = LogsShard::merge(vec![shard_a, shard_b]);
    assert_eq!(merged.matched, 5);
    assert!(merged.facets.is_empty(), "high-card `level` facet dropped");
    assert!(merged.fields.get("level").unwrap().is_high_card());
    assert!(merged.timeline.is_none());
}

#[test]
fn merge_empty_is_identity() {
    let merged = LogsShard::merge(Vec::new());
    assert_eq!(merged.matched, 0);
    assert!(merged.facets.is_empty());
    assert!(merged.timeline.is_none());
    assert!(merged.fields.is_empty());
}

#[test]
fn merge_ignores_interspersed_default_shards() {
    // `engine::run` folds every source's shard through one `merge`, and a
    // failed source (unmapped SFST, failed WAL-tail scan) evaluates to
    // `LogsShard::default()`, so injecting default shards into the merge
    // must not change the result (they are the monoid identity). Stronger
    // than `merge_empty_is_identity`, which only covers the all-empty input.
    let real = || LogsShard {
        matched: 4,
        facets: vec![sfst::FacetResult {
            field: "level".into(),
            values: vec![("info".into(), 4)],
        }],
        timeline: None,
        fields: vec![sfst::FieldEntry {
            name: "level".into(),
            cardinality: 3,
            tier: sfst::FieldTier::Low,
        }]
        .into(),
    };

    let alone = LogsShard::merge(vec![real()]);
    let with_defaults = LogsShard::merge(vec![LogsShard::default(), real(), LogsShard::default()]);

    assert_eq!(with_defaults.matched, alone.matched);
    assert_eq!(with_defaults.facets, alone.facets);
    assert_eq!(with_defaults.timeline, alone.timeline);
    assert_eq!(
        with_defaults.fields.get("level").map(|e| e.cardinality),
        alone.fields.get("level").map(|e| e.cardinality),
    );
}

/// Every ordering of `0..n`, as index lists (Heap's algorithm).
fn permutations(n: usize) -> Vec<Vec<usize>> {
    fn heap(k: usize, items: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if k <= 1 {
            out.push(items.clone());
            return;
        }
        for i in 0..k {
            heap(k - 1, items, out);
            let j = if k.is_multiple_of(2) { i } else { 0 };
            items.swap(j, k - 1);
        }
    }
    let mut items: Vec<usize> = (0..n).collect();
    let mut out = Vec::new();
    heap(n, &mut items, &mut out);
    out
}

fn field(name: &str, cardinality: u32, tier: sfst::FieldTier) -> sfst::FieldEntry {
    sfst::FieldEntry {
        name: name.into(),
        cardinality,
        tier,
    }
}

/// A timeline on a 3-bucket grid with the given dimensions and per-bucket
/// counts (`unset` = bucket index).
fn timeline(dimensions: &[&str], counts: [Vec<u64>; 3]) -> sfst::Timeline {
    let grid = sfst::Grid::new(0, 10, 3);
    let mut buckets = Vec::new();
    for (i, counts) in counts.into_iter().enumerate() {
        buckets.push(sfst::Bucket {
            counts,
            unset: i as u64,
        });
    }
    sfst::Timeline {
        grid,
        dimensions: dimensions.iter().map(|d| d.to_string()).collect(),
        buckets,
    }
}

/// Four shards that exercise every part of the fold: `host` has a
/// different non-high tier in each source that has it (the tier of the
/// lowest-indexed one wins), `trace` is high-card in one source only (its
/// facet is dropped against the final table), `seq` unions past
/// `MAX_FACET_VALUES` only across shards (each shard alone is under the
/// cap, so a cap applied to an intermediate state would keep different
/// values), and one shard has no timeline.
fn shards() -> Vec<LogsShard> {
    use sfst::FieldTier::{High, Low, Mid};
    // `seq` values: shard k carries 400 values, v{k*300 + i}; the windows
    // overlap, so overlapping values sum and the union is 1300 values.
    let seq = |k: usize, count: u32| sfst::FacetResult {
        field: "seq".into(),
        values: (0..400)
            .map(|i| (format!("v{:05}", k * 300 + i), count))
            .collect(),
    };
    vec![
        LogsShard {
            matched: 10,
            facets: vec![
                seq(0, 1),
                sfst::FacetResult {
                    field: "level".into(),
                    values: vec![("info".into(), 7), ("warn".into(), 3)],
                },
            ],
            timeline: Some(timeline(
                &["info", "warn"],
                [vec![1, 2], vec![3, 0], vec![0, 4]],
            )),
            fields: vec![
                field("level", 2, Low),
                field("seq", 400, Mid),
                field("trace", 5, Low),
            ]
            .into(),
        },
        LogsShard {
            matched: 5,
            facets: vec![
                seq(1, 2),
                sfst::FacetResult {
                    field: "trace".into(),
                    values: vec![("t1".into(), 5)],
                },
            ],
            timeline: None,
            fields: vec![
                field("host", 30, Mid),
                field("seq", 400, Mid),
                field("trace", 5, Low),
            ]
            .into(),
        },
        LogsShard {
            matched: 7,
            facets: vec![seq(2, 3)],
            timeline: Some(timeline(&["error"], [vec![5], vec![0], vec![2]])),
            fields: vec![
                field("host", 3, Low),
                field("seq", 400, Mid),
                field("trace", 9000, High),
            ]
            .into(),
        },
        LogsShard {
            matched: 1,
            facets: vec![
                seq(3, 1),
                sfst::FacetResult {
                    field: "level".into(),
                    values: vec![("error".into(), 1)],
                },
            ],
            timeline: Some(timeline(
                &["warn", "error"],
                [vec![0, 1], vec![0, 0], vec![1, 0]],
            )),
            fields: vec![
                field("host", 2, Low),
                field("level", 3, Low),
                field("seq", 400, Mid),
            ]
            .into(),
        },
    ]
}

#[test]
fn accumulator_is_independent_of_the_order_shards_are_added_in() {
    // `run` adds each source's shard, with its source index, as the source
    // finishes; any completion order must give the merge of the shards in
    // source order.
    let expected = LogsShard::merge(shards());
    for order in permutations(4) {
        let mut slots: Vec<Option<LogsShard>> = shards().into_iter().map(Some).collect();
        let mut acc = StatsAcc::default();
        for &index in &order {
            acc.add(index, slots[index].take().unwrap());
        }
        let got = acc.finish();
        assert_eq!(got.matched, expected.matched, "{order:?}");
        assert_eq!(got.facets, expected.facets, "{order:?}");
        assert_eq!(got.timeline, expected.timeline, "{order:?}");
        assert_eq!(got.fields, expected.fields, "{order:?}");
    }
}

#[test]
fn merge_applies_the_tier_rule_and_the_facet_cap_to_the_complete_fold() {
    use sfst::FieldTier::{High, Low, Mid};
    let merged = LogsShard::merge(shards());
    assert_eq!(merged.matched, 23);

    // `host` is Mid in source 1, Low in 2 and 3: source 1 is the lowest
    // index that has it. `trace` is high-card in source 2 only.
    let fields: sfst::FieldTable = vec![
        field("host", 30, Mid),
        field("level", 3, Low),
        field("seq", 400, Mid),
        field("trace", 9000, High),
    ]
    .into();
    assert_eq!(merged.fields, fields);

    // `trace` is dropped and `level` sums. `seq` unions 1300 values whose
    // summed counts differ from any one shard's, and keeps the top 1000 of
    // the complete sums (ranked here from the sums themselves).
    let names: Vec<&str> = merged.facets.iter().map(|f| f.field.as_str()).collect();
    assert_eq!(names, vec!["level", "seq"]);
    assert_eq!(
        merged.facets[0].values,
        vec![("error".into(), 1), ("info".into(), 7), ("warn".into(), 3)]
    );

    let mut sums: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    for (k, count) in [(0usize, 1u32), (1, 2), (2, 3), (3, 1)] {
        for i in 0..400 {
            *sums.entry(format!("v{:05}", k * 300 + i)).or_insert(0) += count;
        }
    }
    let mut ranked: Vec<(String, u32)> = sums.into_iter().collect();
    ranked.sort_by_key(|value| std::cmp::Reverse(value.1));
    ranked.truncate(crate::logs::merge::MAX_FACET_VALUES);
    ranked.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(merged.facets[1].values, ranked);

    // The timeline unions dimensions by name and sums by bucket; the
    // shard without one adds nothing.
    let timeline = merged.timeline.expect("three shards have one");
    assert_eq!(timeline.dimensions, vec!["error", "info", "warn"]);
    let counts: Vec<Vec<u64>> = timeline.buckets.iter().map(|b| b.counts.clone()).collect();
    assert_eq!(counts, vec![vec![6, 1, 2], vec![0, 3, 0], vec![2, 0, 5]]);
    let unset: Vec<u64> = timeline.buckets.iter().map(|b| b.unset).collect();
    assert_eq!(unset, vec![0, 3, 6]);
}

#[test]
fn accumulators_of_any_partition_merge_into_the_sequential_fold() {
    // `run` gives each worker its own accumulator and merges them once all
    // sources are in: every way of spreading the shards over three
    // accumulators (some left empty), each fed in either order and merged
    // in either order, must give the merge of the shards in source order.
    let expected = LogsShard::merge(shards());
    let parts = 3;
    let mut assignments = 1;
    for _ in 0..shards().len() {
        assignments *= parts;
    }
    for assignment in 0..assignments {
        // Shard `index` goes to part `(assignment / parts^index) % parts`.
        let mut owner = Vec::new();
        let mut rest = assignment;
        for _ in 0..shards().len() {
            owner.push(rest % parts);
            rest /= parts;
        }
        for reverse_adds in [false, true] {
            for reverse_merge in [false, true] {
                let mut slots: Vec<Option<LogsShard>> = shards().into_iter().map(Some).collect();
                let mut indexes: Vec<usize> = (0..slots.len()).collect();
                if reverse_adds {
                    indexes.reverse();
                }
                let mut accs: Vec<StatsAcc> = (0..parts).map(|_| StatsAcc::default()).collect();
                for index in indexes {
                    accs[owner[index]].add(index, slots[index].take().unwrap());
                }
                if reverse_merge {
                    accs.reverse();
                }
                let mut merged = StatsAcc::default();
                for acc in accs {
                    merged.merge(acc);
                }
                let got = merged.finish();
                let ctx =
                    format!("{owner:?} reverse_adds={reverse_adds} reverse_merge={reverse_merge}");
                assert_eq!(got.matched, expected.matched, "{ctx}");
                assert_eq!(got.facets, expected.facets, "{ctx}");
                assert_eq!(got.timeline, expected.timeline, "{ctx}");
                assert_eq!(got.fields, expected.fields, "{ctx}");
            }
        }
    }
}
