//! Step 1: statistics (the aggregatable step).
//!
//! Computes a query's matched count, facets, histogram, and field table.
//! [`LogsShard::evaluate`] turns one candidate (a file or an in-memory
//! chunk) into a [`LogsShard`], and [`LogsShard::merge`] folds shards
//! into one. The fold is associative with the
//! [`Default`](LogsShard::default) shard as identity, so a node can merge
//! the files it owns and a parent can merge the children's shards with
//! the same function — the result is identical to merging every file at
//! once. That's the basis for fanning the query out across nodes without
//! opening every file in one place.
//!
//! [`StatsAcc`] is the running form of the same fold: [`run`](super::run)
//! adds each source's shard as soon as the source is evaluated, so no
//! query holds more than one shard per source in flight, and the result
//! does not depend on the order the shards arrive in. `LogsShard::merge`
//! is that accumulator fed a `Vec`.

use super::engine::SfstCandidate;
use super::evaluate;
use super::merge::{FacetAcc, FieldTableAcc, TimelineAcc};
use super::query::LogsQuery;

/// One file's (or one node's) contribution to a query's statistics:
/// matched count, facets, histogram, and field table — everything in
/// step 1, with no materialized rows.
///
/// A shard is the unit of delegated work: [`LogsShard::evaluate`] produces
/// one per source and [`LogsShard::merge`] folds them (see the module docs
/// for the fan-out argument).
#[derive(Debug, Default)]
pub struct LogsShard {
    /// Filter-matching logs within the window.
    pub matched: u64,
    /// Per-field facet counts (unmerged across files until [`merge`]).
    ///
    /// [`merge`]: LogsShard::merge
    pub facets: Vec<sfst::FacetResult>,
    /// The histogram on the query grid, or `None` if this shard
    /// contributed none (the histogram field is high-card here, or the
    /// timeline errored). Merging keeps it `None` only when *no* shard
    /// had one.
    pub timeline: Option<sfst::Timeline>,
    /// This file's field table, all tiers kept. Merging unions tables and
    /// marks a field `High` if high-card in *any* shard (see
    /// `FieldTableAcc`); the offerable-set drop happens at the root.
    pub fields: sfst::FieldTable,
}

impl LogsShard {
    /// Fold per-file (or per-node) shards into one: `matched` sums;
    /// facets and timelines combine via the cross-file merge helpers;
    /// field tables merge via `FieldTableAcc`. The fold keeps the
    /// module's monoid property, so it is safe at every fan-out level.
    ///
    /// Facets for a field that is high-card in *any* shard are dropped
    /// here — each shard's [`LogsShard::evaluate`] already skips a field
    /// high-card in its own file, and this completes the rule across
    /// shards so the facet set stays consistent with the offerable
    /// `available_fields`. The merged `timeline` is `None` only when no
    /// shard contributed one. The shards are taken to be in source order
    /// (the field table's tier rule reads it); this is `StatsAcc` fed
    /// them in that order.
    pub fn merge(shards: Vec<LogsShard>) -> LogsShard {
        let mut acc = StatsAcc::default();
        for (index, shard) in shards.into_iter().enumerate() {
            acc.add(index, shard);
        }
        acc.finish()
    }

    /// Evaluate one candidate into a [`LogsShard`] — step 1 for a single
    /// source. Opens the source, computes the matched count, facets,
    /// histogram, and field table against the query's
    /// [`grid`](LogsQuery::grid), and returns a fully-owned shard (the
    /// reader and the open file are dropped before returning).
    ///
    /// Any failure — unreadable/corrupt file, a per-computation error — is
    /// logged and degrades that part to empty (an empty shard if the file
    /// can't be opened), so one bad file never sinks the others when its
    /// shard is merged.
    ///
    /// Facets are picked against *this file's* table — see
    /// `eligible_facet_fields` for the rule; a field high-card in some
    /// *other* file is dropped later, in [`LogsShard::merge`].
    ///
    /// Standalone entry point for callers holding only a candidate; it is
    /// the statistics half of the evaluation [`run`](super::engine::run)
    /// makes of each source.
    pub fn evaluate(candidate: &SfstCandidate, query: &LogsQuery) -> LogsShard {
        evaluate::sfst(candidate, query, None).shard
    }
}

/// The running form of [`LogsShard::merge`]: shards are added one at a
/// time, each with its source's index in the query's source order, and
/// [`finish`](Self::finish) gives what `merge` gives for the same shards
/// in index order, whatever order they were added in (see the `merge`
/// module for why each part is order-independent). Accumulators fed
/// disjoint sets of sources [`merge`](Self::merge) into the accumulator fed
/// all of them, so a query's workers each fold into their own.
#[derive(Debug, Default)]
pub(super) struct StatsAcc {
    matched: u64,
    facets: FacetAcc,
    timeline: TimelineAcc,
    fields: FieldTableAcc,
}

impl StatsAcc {
    pub(super) fn add(&mut self, index: usize, shard: LogsShard) {
        self.matched += shard.matched;
        self.fields.add(index, &shard.fields);
        self.facets.add(shard.facets);
        if let Some(timeline) = shard.timeline {
            self.timeline.add(timeline);
        }
    }

    /// Fold another accumulator in, as if its shards had been added here.
    /// The two must hold disjoint sources (the field table's tier rule
    /// compares their indexes).
    pub(super) fn merge(&mut self, other: StatsAcc) {
        self.matched += other.matched;
        self.fields.merge(other.fields);
        self.facets.merge(other.facets);
        self.timeline.merge(other.timeline);
    }

    /// The merged shard. Facets for a field that is high-card in the final
    /// field table are dropped here, against the complete table.
    pub(super) fn finish(self) -> LogsShard {
        let fields = self.fields.finish();
        let mut facets = Vec::new();
        for facet in self.facets.finish() {
            let high_card = fields
                .get(facet.field.as_str())
                .is_some_and(|entry| entry.is_high_card());
            if !high_card {
                facets.push(facet);
            }
        }
        LogsShard {
            matched: self.matched,
            facets,
            timeline: self.timeline.finish(),
            fields,
        }
    }
}

/// The query's facet fields that are usable in *this* file: present in its
/// table and not high-card here. Unknown fields would make `facets()` error
/// and cost the whole file's stats; a field high-card in this file is
/// skipped now, and the cross-file half of the rule — drop a field
/// high-card in *any* shard — happens in [`LogsShard::merge`]. The query's
/// `facet_fields` is already non-empty (the builder applies the default).
/// Shared with the WAL row scan ([`super::wal_scan`]), which applies the
/// same per-file rule.
pub(super) fn eligible_facet_fields(
    requested: &[String],
    fields: &sfst::FieldTable,
) -> Vec<String> {
    requested
        .iter()
        .filter(|name| fields.get(name).is_some_and(|f| !f.is_high_card()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests;
