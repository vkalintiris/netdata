// SPDX-License-Identifier: GPL-3.0-or-later
//! The scored metrics, and what the writers make of them.
//!
//! Every writer needs the [`Weights`], the metrics the engine was given (a [`Weight`] names one by its
//! position) and the request. What each shape takes:
//!
//! - All shapes: [`Weights::windows`] (the times; `baseline_points` is `points << shifts`),
//!   [`Weights::options`] (to echo, and `rfc3339`/`minify`), the method and time grouping of the
//!   request, [`Weights::statistics`] (`binary_searches` is always 0; `db_points_per_tier` has one entry
//!   per tier of the daemon), `correlated_dimensions` = `results.len()`, `total_dimensions_count` =
//!   [`Weights::examined`], and `result_limit` when [`Weights::limit`] is not 0: `total` =
//!   `results.len()`, `returned` = dimensions written, unit `dimensions`.
//! - v1 charts (`/api/v1/metric_correlations`): the `selected` results by instance:
//!   `correlated_charts.{instance id}.{context, dimensions.{dimension name: value}}`. A v1 writer answers
//!   404 "no results produced." when it writes no dimension.
//! - v1 contexts (`/api/v1/weights`): contexts with `context_selected`, their instances with
//!   `instance_selected`, their dimensions with `selected`. The `weight` of an instance or context is
//!   the average over all its results, shown or not. Same 404.
//! - v2/v3 per dimension (no `group_by`): a row per `selected` result with its value and its
//!   `highlighted` and `baseline` totals (`[min, avg, max, sum, count, anomaly_count]`, the baseline
//!   only when `windows.baseline` is there). After the rows of an instance, context or node a row for it,
//!   made with [`Aggregate`](crate::Aggregate) over all its results, written when it is `*_selected`;
//!   its weight is the average. Dictionaries: hostname, machine GUID and node id of the instance's
//!   node, with the sum of `duration` over its results; context id and units; instance id and name;
//!   dimension id and name. The writer also needs the versions and timings of the request.
//! - v2/v3 grouped: [`Weights::group`]; `result_limit` then counts `groups`, with `total` =
//!   [`Groups::total`](crate::Groups::total) and `returned` = the number of groups.
//! - MCP: [`Weights::strongest`] with a limit of 50 unless more than 30 is asked (never under 30),
//!   on a request with `measured_scores`; per row the value, `highlighted`, hostname, context, instance
//!   id, dimension name and the labels of the instance.

use std::{collections::HashSet, time::Duration};

use nd_base::STORAGE_TIERS;
use nd_query::{MetricInput, Options, Stats};

use crate::request::{Method, Windows};

/// The score of one metric.
#[derive(Clone, Debug, PartialEq)]
pub struct Weight {
    /// Its position in the metrics the engine was given.
    pub metric: usize,
    /// Never negative. With spread scores 0 is the strongest and everything is below 1; else larger is
    /// stronger.
    pub value: f64,
    /// The stored points of the highlighted window.
    pub highlighted: Stats,
    /// Those of the baseline window, for the methods that have one.
    pub baseline: Stats,
    /// Time spent on this metric.
    pub duration: Duration,
    /// Within the limit; always true without one.
    pub selected: bool,
    /// Its instance, context or node has a selected result.
    pub instance_selected: bool,
    pub context_selected: bool,
    pub node_selected: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Statistics {
    pub db_queries: u64,
    /// Rows the queries made (`query_result_points`).
    pub result_points: u64,
    /// Stored points read.
    pub db_points: u64,
    pub db_points_per_tier: [u64; STORAGE_TIERS],
}

#[derive(Clone, Debug)]
pub struct Weights {
    pub method: Method,
    pub windows: Windows,
    /// The options in effect, as answers echo them.
    pub options: Options,
    /// The scores are ranks, smaller being stronger.
    pub spread: bool,
    pub limit: usize,
    /// In the order of the metrics given, so that those of one instance, context or node follow each
    /// other.
    pub results: Vec<Weight>,
    /// The metrics that were looked at.
    pub examined: usize,
    pub statistics: Statistics,
    pub duration: Duration,
}

/// The node, context, instance and dimension of a metric: what orders equal scores.
fn identity(metric: &MetricInput) -> (&str, &str, &str, &str) {
    let instance = &metric.instance;
    (
        &instance.node.machine_guid,
        &instance.context.id,
        &instance.id,
        &metric.id,
    )
}

impl Weights {
    /// Stronger results first; `metrics` are those the engine was given.
    fn compare(&self, metrics: &[MetricInput], a: &Weight, b: &Weight) -> std::cmp::Ordering {
        let by_value = a.value.total_cmp(&b.value);
        let by_value = if self.spread {
            by_value
        } else {
            by_value.reverse()
        };
        by_value.then_with(|| {
            let of = |w: &Weight| metrics.get(w.metric).map(identity);
            of(a).cmp(&of(b))
        })
    }

    /// The `n` strongest results, the strongest first.
    pub fn strongest<'a>(&'a self, metrics: &[MetricInput], n: usize) -> Vec<&'a Weight> {
        let mut all: Vec<&Weight> = self.results.iter().collect();
        if n < all.len() {
            if n == 0 {
                return Vec::new();
            }
            all.select_nth_unstable_by(n - 1, |a, b| self.compare(metrics, a, b));
            all.truncate(n);
        }
        all.sort_unstable_by(|a, b| self.compare(metrics, a, b));
        all
    }

    /// Marks what a limit keeps, and the instances, contexts and nodes of what it keeps.
    pub(crate) fn select(&mut self, metrics: &[MetricInput]) {
        if self.limit == 0 || self.limit >= self.results.len() {
            return;
        }
        let kept: HashSet<usize> = self
            .strongest(metrics, self.limit)
            .iter()
            .map(|w| w.metric)
            .collect();
        let mut nodes = HashSet::new();
        let mut contexts = HashSet::new();
        let mut instances = HashSet::new();
        for (node, context, instance, _) in
            kept.iter().filter_map(|&m| metrics.get(m)).map(identity)
        {
            nodes.insert(node);
            contexts.insert((node, context));
            instances.insert((node, context, instance));
        }
        for weight in &mut self.results {
            let Some((node, context, instance, _)) = metrics.get(weight.metric).map(identity)
            else {
                continue;
            };
            weight.selected = kept.contains(&weight.metric);
            weight.node_selected = nodes.contains(node);
            weight.context_selected = contexts.contains(&(node, context));
            weight.instance_selected = instances.contains(&(node, context, instance));
        }
    }
}

/// Replaces scores with their rank among the distinct scores: the largest becomes 0, the smallest
/// `1 - 1/n`. Shares of samples (`volume` over a zero baseline) are first brought to the scale of the
/// largest ratio. C: `spread_results_evenly()`.
pub(crate) fn spread(scores: &mut [(f64, bool)]) {
    let largest = scores
        .iter()
        .filter(|(_, share)| !share)
        .fold(0.0, |a: f64, &(v, _)| a.max(v));
    let scale = if largest == 0.0 { 1.0 } else { largest };
    for (value, share) in scores.iter_mut() {
        if *share {
            *value *= scale;
        }
    }
    let mut distinct: Vec<f64> = scores.iter().map(|&(v, _)| v).collect();
    distinct.sort_unstable_by(f64::total_cmp);
    distinct.dedup();
    let weight = 1.0 / distinct.len() as f64;
    for (value, _) in scores.iter_mut() {
        let rank = distinct.partition_point(|&d| d <= *value);
        *value = 1.0 - (rank as f64 * weight).min(1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_replace_scores() {
        let mut scores = [(4.0, false), (1.0, false), (4.0, false), (0.5, true)];
        spread(&mut scores);
        // 0.5 of the samples times the largest ratio, 4, is 2
        let values: Vec<f64> = scores.iter().map(|s| s.0).collect();
        assert_eq!(values, [0.0, 1.0 - 1.0 / 3.0, 0.0, 1.0 - 2.0 / 3.0]);
    }
}
