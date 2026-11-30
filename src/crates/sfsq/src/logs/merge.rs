//! Pure cross-shard merge helpers for the statistics step.
//!
//! Each fold is an accumulator a source's result is added to as soon as it
//! is ready and that is finished once at the end. The engine
//! ([`run`](super::run)) folds each source's [`LogsShard`] into them as the
//! source finishes; [`LogsShard::merge`] is the same accumulators fed a
//! `Vec`, and [`merge_timelines`] (also used by the traces engine) the
//! timeline one fed a `Vec`. The folds are pure
//! (no I/O, no wire shaping, entirely on `sfst` types) and their results
//! do not depend on the order sources are added in: counts add, sets
//! union, the facet cap applies once at the end, and the field table's
//! one order-dependent choice is pinned to the lowest source index.
//!
//! [`LogsShard`]: super::LogsShard
//! [`LogsShard::merge`]: super::LogsShard::merge

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;

/// Hard ceiling on the number of values a merged facet may carry.
///
/// Per-shard facets are bounded by facet eligibility: a field must sit
/// below the high-card cutoff (10× the producer's cardinality
/// threshold; <1000 distinct values with the default) to be faceted at
/// all. The cross-shard union is not: the value count grows with the
/// window, the file count, and each file's cardinality, so a
/// near-unique-per-log field (e.g. journald's `__SEQNUM` in small,
/// fast-rotated files) can union into many thousands of options — a
/// response-size liability and useless as a facet. When the union
/// exceeds the cap, the top values by count survive.
pub const MAX_FACET_VALUES: usize = 1000;

/// Running union of per-shard `sfst::FacetResult` sets: fields union by
/// name and each value's counts sum across shards.
/// [`finish`](Self::finish) applies [`MAX_FACET_VALUES`], so the cap sees
/// the complete sums and never an intermediate state.
#[derive(Debug, Default)]
pub(crate) struct FacetAcc {
    // Accumulated in `u64` so summing across many shards can't wrap
    // `u32::MAX` mid-merge; `finish` saturates back to the `u32` counts
    // `sfst::FacetResult::values` holds.
    by_field: BTreeMap<String, BTreeMap<String, u64>>,
}

impl FacetAcc {
    pub(crate) fn add(&mut self, facets: Vec<sfst::FacetResult>) {
        for facet in facets {
            let bucket = self.by_field.entry(facet.field).or_default();
            for (value, count) in facet.values {
                *bucket.entry(value).or_insert(0) += u64::from(count);
            }
        }
    }

    /// Fold another accumulator in: the same union and sums as adding its
    /// facets here.
    pub(crate) fn merge(&mut self, other: FacetAcc) {
        for (field, values) in other.by_field {
            let bucket = self.by_field.entry(field).or_default();
            for (value, count) in values {
                *bucket.entry(value).or_insert(0) += count;
            }
        }
    }

    /// The union, fields sorted by name and values in lexicographic order
    /// (the iteration-order contract documented on `sfst::FacetResult`); a
    /// field over [`MAX_FACET_VALUES`] keeps its top values by count (ties
    /// broken lexicographically-first), then restores lexicographic order.
    /// Nothing added yields an empty set.
    pub(crate) fn finish(self) -> Vec<sfst::FacetResult> {
        let mut out = Vec::with_capacity(self.by_field.len());
        for (field, values) in self.by_field {
            let mut values: Vec<(String, u64)> = values.into_iter().collect();
            if values.len() > MAX_FACET_VALUES {
                // Stable sort over the BTreeMap's lexicographic order:
                // equal counts keep it, so the cutoff is deterministic.
                values.sort_by_key(|value| std::cmp::Reverse(value.1));
                values.truncate(MAX_FACET_VALUES);
                values.sort_by(|a, b| a.0.cmp(&b.0));
            }
            let mut narrowed = Vec::with_capacity(values.len());
            for (value, count) in values {
                narrowed.push((value, count.min(u64::from(u32::MAX)) as u32));
            }
            out.push(sfst::FacetResult {
                field,
                values: narrowed,
            });
        }
        out
    }
}

/// Running bucket-wise sum of per-shard timelines on one grid, with the
/// dimensions unioned by name. `None` until the first timeline is added.
#[derive(Debug, Default)]
pub(crate) struct TimelineAcc {
    sum: Option<TimelineSum>,
}

#[derive(Debug)]
struct TimelineSum {
    grid: sfst::Grid,
    // Per dimension, its count in each bucket of `grid`.
    counts: BTreeMap<String, Vec<u64>>,
    unset: Vec<u64>,
}

impl TimelineAcc {
    /// Add one timeline. Every timeline must share the grid of the first
    /// and carry one bucket per grid bucket; both are asserted, since a
    /// mismatch would silently sum misaligned buckets.
    pub(crate) fn add(&mut self, timeline: sfst::Timeline) {
        let sum = self.sum.get_or_insert_with(|| TimelineSum {
            grid: timeline.grid,
            counts: BTreeMap::new(),
            unset: vec![0; timeline.grid.num_buckets],
        });
        assert_eq!(timeline.grid, sum.grid);
        assert_eq!(timeline.buckets.len(), sum.grid.num_buckets);

        // Column by column: a dimension named twice in one timeline sums
        // both of its columns into the one union column.
        for (local, dimension) in timeline.dimensions.iter().enumerate() {
            if !sum.counts.contains_key(dimension) {
                sum.counts
                    .insert(dimension.clone(), vec![0; sum.grid.num_buckets]);
            }
            let column = sum.counts.get_mut(dimension).expect("inserted above");
            for (total, bucket) in column.iter_mut().zip(&timeline.buckets) {
                *total += bucket.counts[local];
            }
        }
        for (total, bucket) in sum.unset.iter_mut().zip(&timeline.buckets) {
            *total += bucket.unset;
        }
    }

    /// Fold another accumulator in: the same sums as adding its timelines
    /// here. Both must be on one grid, asserted as in [`add`](Self::add).
    pub(crate) fn merge(&mut self, other: TimelineAcc) {
        let Some(other) = other.sum else {
            return;
        };
        let Some(sum) = &mut self.sum else {
            self.sum = Some(other);
            return;
        };
        assert_eq!(other.grid, sum.grid);
        for (dimension, column) in other.counts {
            match sum.counts.get_mut(&dimension) {
                Some(totals) => {
                    for (total, count) in totals.iter_mut().zip(&column) {
                        *total += count;
                    }
                }
                None => {
                    sum.counts.insert(dimension, column);
                }
            }
        }
        for (total, unset) in sum.unset.iter_mut().zip(&other.unset) {
            *total += unset;
        }
    }

    /// The summed timeline, dimensions sorted by name, or `None` if no
    /// timeline was added.
    pub(crate) fn finish(self) -> Option<sfst::Timeline> {
        let sum = self.sum?;
        let dimensions: Vec<String> = sum.counts.keys().cloned().collect();
        let mut buckets: Vec<sfst::Bucket> = Vec::with_capacity(sum.grid.num_buckets);
        for (bucket_index, &unset) in sum.unset.iter().enumerate() {
            let mut counts = Vec::with_capacity(dimensions.len());
            for column in sum.counts.values() {
                counts.push(column[bucket_index]);
            }
            buckets.push(sfst::Bucket { counts, unset });
        }
        Some(sfst::Timeline {
            grid: sum.grid,
            dimensions,
            buckets,
        })
    }
}

/// Merge per-shard `sfst::Timeline`s into a single combined timeline.
///
/// Precondition: every input shares the same `sfst::Grid` — the caller
/// builds every timeline off the one query grid — and each input's
/// `buckets.len()` equals `grid.num_buckets`. Both are asserted: a
/// mismatch would silently merge misaligned buckets. Dimensions are
/// unioned and sorted lexicographically; each input's per-bucket counts
/// are summed onto the union's columns, and `unset` sums bucket-wise.
///
/// Returns `None` if `per_file` is empty.
pub fn merge_timelines(per_file: Vec<sfst::Timeline>) -> Option<sfst::Timeline> {
    let mut acc = TimelineAcc::default();
    for timeline in per_file {
        acc.add(timeline);
    }
    acc.finish()
}

/// Running union of per-shard field tables, keyed by field name and
/// sorted by it when finished (a file's table is tier-ordered; the merged
/// one is not).
///
/// Keeps **every** field across **all** tiers: a field is
/// `sfst::FieldTier::High` if it is high-card in *any* table, otherwise it
/// has its tier in the lowest-indexed source that has it (each table is
/// added with its source's index in the query's source order, so the
/// result does not depend on the order tables are added in); its
/// `cardinality` is the max across tables (cardinality is a per-file
/// concept, so the max is a conservative estimate).
///
/// Merging merged tables gives what merging all tables at once gives, so
/// the fold is safe at every level of a fan-out. High-card fields are
/// *kept* (marked `High`), not removed — a downstream merge must still see
/// that a field is high-card somewhere to apply the rule. The drop from the
/// offerable set happens once, at the root, when [`run`](super::run)
/// builds `available_fields`.
#[derive(Debug, Default)]
pub(crate) struct FieldTableAcc {
    // Hashed rather than ordered: every field of every source is looked up
    // here, and the order is only needed once, at `finish`.
    by_name: FxHashMap<String, FieldAcc>,
}

#[derive(Debug)]
struct FieldAcc {
    cardinality: u32,
    // The lowest source index that has the field, and the field's tier there.
    first: (usize, sfst::FieldTier),
    high: bool,
}

impl FieldTableAcc {
    pub(crate) fn add(&mut self, index: usize, table: &sfst::FieldTable) {
        for field in table.iter() {
            match self.by_name.get_mut(field.name.as_str()) {
                Some(acc) => {
                    acc.cardinality = acc.cardinality.max(field.cardinality);
                    acc.high |= field.is_high_card();
                    if index < acc.first.0 {
                        acc.first = (index, field.tier);
                    }
                }
                None => {
                    self.by_name.insert(
                        field.name.clone(),
                        FieldAcc {
                            cardinality: field.cardinality,
                            first: (index, field.tier),
                            high: field.is_high_card(),
                        },
                    );
                }
            }
        }
    }

    /// Fold another accumulator in: per field the max cardinality, high-card
    /// in either, and the tier of the lower source index. Each source is
    /// added to one accumulator only, so the two never hold the same index.
    pub(crate) fn merge(&mut self, other: FieldTableAcc) {
        for (name, theirs) in other.by_name {
            match self.by_name.get_mut(name.as_str()) {
                Some(acc) => {
                    acc.cardinality = acc.cardinality.max(theirs.cardinality);
                    acc.high |= theirs.high;
                    if theirs.first.0 < acc.first.0 {
                        acc.first = theirs.first;
                    }
                }
                None => {
                    self.by_name.insert(name, theirs);
                }
            }
        }
    }

    pub(crate) fn finish(self) -> sfst::FieldTable {
        let mut by_name: Vec<(String, FieldAcc)> = self.by_name.into_iter().collect();
        by_name.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut fields = Vec::with_capacity(by_name.len());
        for (name, acc) in by_name {
            let tier = if acc.high {
                sfst::FieldTier::High
            } else {
                acc.first.1
            };
            fields.push(sfst::FieldEntry {
                name,
                cardinality: acc.cardinality,
                tier,
            });
        }
        fields.into_iter().collect()
    }
}

#[cfg(test)]
mod tests;
