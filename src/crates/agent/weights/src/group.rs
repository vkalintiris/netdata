// SPDX-License-Identifier: GPL-3.0-or-later
//! Totals over several results, and the `group_by` of the v2 and v3 answers.

use std::collections::{HashMap, HashSet};

use nd_query::{Aggregation, GroupBy, MetricInput, Stats};

use crate::result::{Weight, Weights};

/// The results of one instance, context, node or group taken together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aggregate {
    /// NaN while `count` is 0; the same for the next two.
    pub min: f64,
    pub max: f64,
    pub sum: f64,
    pub count: u64,
    pub highlighted: Stats,
    pub baseline: Stats,
}

impl Default for Aggregate {
    fn default() -> Self {
        Self {
            min: f64::NAN,
            max: f64::NAN,
            sum: f64::NAN,
            count: 0,
            highlighted: Stats::default(),
            baseline: Stats::default(),
        }
    }
}

impl Aggregate {
    pub fn add(&mut self, weight: &Weight) {
        if self.count == 0 {
            (self.min, self.max, self.sum) = (weight.value, weight.value, weight.value);
        } else {
            self.min = self.min.min(weight.value);
            self.max = self.max.max(weight.value);
            self.sum += weight.value;
        }
        self.count += 1;
        self.highlighted.merge(&weight.highlighted);
        self.baseline.merge(&weight.baseline);
    }

    pub fn average(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum / self.count as f64
        }
    }

    /// The number that ranks groups.
    fn score(&self, aggregation: Aggregation) -> f64 {
        match aggregation {
            Aggregation::Min => self.min,
            Aggregation::Max | Aggregation::Extremes => self.max,
            Aggregation::Sum | Aggregation::Percentage => self.sum,
            Aggregation::Average => self.average(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub id: String,
    /// The `nm` of the answer, written when it differs from the id.
    pub name: String,
    pub weight: Aggregate,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Groups {
    /// Those within the limit, in the order their first result came.
    pub groups: Vec<Group>,
    /// How many there are without the limit.
    pub total: usize,
}

/// The keys weights can be grouped by; the others are ignored.
const KEYS: GroupBy = GroupBy::DIMENSION
    .union(GroupBy::INSTANCE)
    .union(GroupBy::NODE)
    .union(GroupBy::CONTEXT)
    .union(GroupBy::UNITS);

/// The id and name of the group of a metric: the parts that are asked, in a fixed order.
fn key(metric: &MetricInput, by: GroupBy) -> (String, String) {
    let instance = &metric.instance;
    let node = &instance.node;
    let node_id = || {
        node.node_id
            .map_or_else(|| node.machine_guid.clone(), |id| id.to_string())
    };
    let mut ids = Vec::new();
    let mut names = Vec::new();
    if by.contains(GroupBy::DIMENSION) {
        ids.push(metric.name.to_string());
        names.push(metric.name.to_string());
    }
    if by.contains(GroupBy::INSTANCE) {
        if by.contains(GroupBy::NODE) {
            ids.push(instance.id.clone());
            names.push(instance.name.clone());
        } else {
            ids.push(format!("{}@{}", instance.id, node_id()));
            names.push(format!("{}@{}", instance.name, node.hostname));
        }
    }
    if by.contains(GroupBy::NODE) {
        ids.push(node_id());
        names.push(node.hostname.clone());
    }
    if by.contains(GroupBy::CONTEXT) {
        ids.push(instance.context.id.clone());
        names.push(instance.context.id.clone());
    }
    if by.contains(GroupBy::UNITS) {
        ids.push(instance.context.units.clone());
        names.push(instance.context.units.clone());
    }
    (ids.join(","), names.join(","))
}

impl Weights {
    /// The results grouped, or `None` when `by` has no key that applies and the answer is per dimension.
    /// `metrics` are those the engine was given.
    pub fn group(
        &self,
        metrics: &[MetricInput],
        by: GroupBy,
        aggregation: Aggregation,
    ) -> Option<Groups> {
        let by = by & KEYS;
        if by.is_empty() {
            return None;
        }
        let mut groups: Vec<Group> = Vec::new();
        let mut places: HashMap<String, usize> = HashMap::new();
        for weight in &self.results {
            let Some(metric) = metrics.get(weight.metric) else {
                continue;
            };
            let (id, name) = key(metric, by);
            let place = *places.entry(id.clone()).or_insert_with(|| {
                groups.push(Group {
                    id,
                    name,
                    weight: Aggregate::default(),
                });
                groups.len() - 1
            });
            if let Some(group) = groups.get_mut(place) {
                group.weight.add(weight);
            }
        }

        let total = groups.len();
        if self.limit > 0 && self.limit < total {
            let mut ranked: Vec<usize> = (0..total).collect();
            ranked.sort_unstable_by(|&a, &b| {
                let (Some(a), Some(b)) = (groups.get(a), groups.get(b)) else {
                    return a.cmp(&b);
                };
                let by_score = a
                    .weight
                    .score(aggregation)
                    .total_cmp(&b.weight.score(aggregation));
                let by_score = if self.spread {
                    by_score
                } else {
                    by_score.reverse()
                };
                by_score.then_with(|| a.id.cmp(&b.id))
            });
            let kept: HashSet<usize> = ranked.into_iter().take(self.limit).collect();
            let mut place = 0;
            groups.retain(|_| {
                place += 1;
                kept.contains(&(place - 1))
            });
        }
        Some(Groups { groups, total })
    }
}
