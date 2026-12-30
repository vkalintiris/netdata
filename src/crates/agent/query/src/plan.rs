// SPDX-License-Identifier: GPL-3.0-or-later
//! Which tier answers which part of the window. C: `query-plan.c`.

use nd_base::{STORAGE_TIERS, Seconds};
use nd_storage::{Metric, Retention};

/// Stored points added around a plan, so that the edges can be interpolated.
const EXPAND_POINTS: i64 = 5;
/// Tiers are chosen for at least this many rows.
const MIN_POINTS: usize = 10;

/// What one tier has of one metric, as seen when the query started.
#[derive(Clone, Copy)]
pub(crate) struct TierData<'a> {
    pub metric: &'a dyn Metric,
    pub kept: Option<Retention>,
    pub update_every: Seconds,
}

impl<'a> TierData<'a> {
    pub fn new(metric: &'a dyn Metric, update_every: u32) -> Self {
        Self {
            metric,
            // 0 is a time that is not set
            kept: metric
                .retention()
                .filter(|kept| kept.first != 0 && kept.last != 0),
            update_every: Seconds::from(update_every),
        }
    }
}

/// The retention that covers both.
pub(crate) fn join(a: Option<Retention>, b: Option<Retention>) -> Option<Retention> {
    match (a, b) {
        (Some(a), Some(b)) => Some(Retention {
            first: a.first.min(b.first),
            last: a.last.max(b.last),
        }),
        (one, other) => one.or(other),
    }
}

pub(crate) type Tiers<'a> = [Option<TierData<'a>>; STORAGE_TIERS];

/// What a tier can answer with.
struct Usable {
    first: Seconds,
    last: Seconds,
    update_every: Seconds,
}

/// `None` for a tier without samples or without a known interval.
fn usable(tiers: &Tiers, tier: usize) -> Option<Usable> {
    let data = tiers.get(tier)?.as_ref()?;
    let Retention { first, last } = data.kept?;
    (data.update_every > 0).then_some(Usable {
        first,
        last,
        update_every: data.update_every,
    })
}

/// One part of the window, read from one tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlanEntry {
    pub tier: usize,
    pub after: Seconds,
    pub before: Seconds,
}

/// The parts in time order. There is one per tier at most.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    entries: [PlanEntry; STORAGE_TIERS],
    used: usize,
}

impl Plan {
    pub fn entries(&self) -> &[PlanEntry] {
        self.entries.get(..self.used).unwrap_or_default()
    }

    fn push(&mut self, entry: PlanEntry) {
        if let Some(slot) = self.entries.get_mut(self.used) {
            *slot = entry;
            self.used += 1;
        }
    }

    /// The range to read for entry `i`: a few points more, more still where resolutions meet.
    pub(crate) fn expanded(&self, i: usize, tiers: &Tiers) -> Option<(Seconds, Seconds)> {
        let interval = |i: usize| {
            let entry = self.entries().get(i)?;
            Some(usable(tiers, entry.tier)?.update_every)
        };
        let entry = self.entries().get(i)?;
        let own = interval(i)?;
        let points = |other: i64| {
            let delta = (own - other).abs();
            if delta < own * EXPAND_POINTS {
                EXPAND_POINTS
            } else {
                (delta + own - 1) / own
            }
        };
        let head = match i.checked_sub(1).and_then(interval) {
            Some(previous) => points(previous),
            None if entry.tier == 0 => 0,
            None => EXPAND_POINTS,
        };
        let tail = interval(i + 1).map_or(EXPAND_POINTS, points);
        Some((
            entry.after.saturating_sub(own.saturating_mul(head)),
            entry.before.saturating_add(own.saturating_mul(tail)),
        ))
    }
}

/// The tier with the fewest points that still has half a point per row, or else the finest there is.
fn best_tier(tiers: &Tiers, after: Seconds, before: Seconds, points: usize) -> Option<usize> {
    let first_usable = || (0..STORAGE_TIERS).find(|&t| usable(tiers, t).is_some());
    if before <= after || points == 0 {
        return first_usable();
    }
    let duration = (before - after) as u64;
    let points = if points < MIN_POINTS {
        duration.min(MIN_POINTS as u64)
    } else {
        points as u64
    };
    // in millionths of a point
    let wanted = points.saturating_mul(1_000_000).div_ceil(2);

    let mut best: Option<(usize, u64, bool)> = None;
    for tier in 0..STORAGE_TIERS {
        let Some(data) = usable(tiers, tier).filter(|d| d.first <= before && d.last >= after)
        else {
            continue;
        };
        let weight = duration.saturating_mul(1_000_000) / data.update_every as u64;
        let enough = weight >= wanted;
        let better = match best {
            None => true,
            Some((_, w, true)) => enough && weight <= w,
            Some((_, w, false)) => enough || weight > w,
        };
        if better {
            best = Some((tier, weight, enough));
        }
    }
    best.map(|(tier, ..)| tier).or_else(first_usable)
}

/// `None` when no tier has data for the window.
pub(crate) fn build(
    tiers: &Tiers,
    forced: Option<usize>,
    after: Seconds,
    before: Seconds,
    points: usize,
) -> Option<Plan> {
    let forced = forced.filter(|&t| usable(tiers, t).is_some());
    let selected = match forced {
        Some(tier) => tier,
        None => best_tier(tiers, after, before, points)?,
    };
    let data = usable(tiers, selected)?;
    if data.first > before || data.last < after {
        return None;
    }

    let main = PlanEntry {
        tier: selected,
        after: data.first.max(after),
        before: data.last.min(before),
    };
    let mut plan = Plan::default();
    plan.push(main);

    if forced.is_none() {
        // older data from coarser tiers
        let mut start = main.after;
        if start > after {
            for tier in selected + 1..STORAGE_TIERS {
                let Some(data) = usable(tiers, tier) else {
                    continue;
                };
                if data.first < start && data.first <= before && data.last >= after {
                    let entry = PlanEntry {
                        tier,
                        after: data.first.max(after),
                        before: start,
                    };
                    plan.push(entry);
                    start = entry.after;
                    if start <= after {
                        break;
                    }
                }
            }
        }
        // newer data from finer tiers
        let mut end = main.before;
        if end < before {
            for tier in (0..selected).rev() {
                let Some(data) = usable(tiers, tier) else {
                    continue;
                };
                if data.last > end && data.first <= before && data.last >= after {
                    let entry = PlanEntry {
                        tier,
                        after: end,
                        before: data.last.min(before),
                    };
                    plan.push(entry);
                    end = entry.before;
                    if end >= before {
                        break;
                    }
                }
            }
        }
    }

    let used = plan.used;
    plan.entries.get_mut(..used)?.sort_by_key(|e| e.after);
    let valid = |e: &PlanEntry| {
        e.after != 0
            && e.before != 0
            && e.after <= e.before
            && e.after >= after
            && e.before <= before
    };
    plan.entries().iter().all(valid).then_some(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nd_storage::{Collector, Cursor, MetricGroup, Priority};
    use std::sync::Arc;

    struct Kept(Seconds, Seconds);

    impl Metric for Kept {
        fn id(&self) -> uuid::Uuid {
            uuid::Uuid::nil()
        }
        fn retention(&self) -> Option<Retention> {
            Some(Retention {
                first: self.0,
                last: self.1,
            })
        }
        fn update_every(&self) -> u32 {
            1
        }
        fn collect(&self, _: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
            unimplemented!("not collected")
        }
        fn query(&self, _: Seconds, _: Seconds, _: Priority) -> Box<dyn Cursor> {
            unimplemented!("not read")
        }
        fn page_time_to_close(&self) -> Option<Seconds> {
            None
        }
    }

    // The cases of C's query_plan_unittest(): three tiers, their retention and intervals.
    fn plan_of(
        kept: &[(Seconds, Seconds, u32)],
        forced: Option<usize>,
        after: Seconds,
        before: Seconds,
        points: usize,
    ) -> Option<Vec<(usize, Seconds, Seconds)>> {
        let metrics: Vec<Kept> = kept.iter().map(|k| Kept(k.0, k.1)).collect();
        let mut tiers: Tiers = [None; STORAGE_TIERS];
        for (slot, (metric, k)) in tiers.iter_mut().zip(metrics.iter().zip(kept)) {
            *slot = Some(TierData::new(metric, k.2));
        }
        let plan = build(&tiers, forced, after, before, points)?;
        Some(
            plan.entries()
                .iter()
                .map(|e| (e.tier, e.after, e.before))
                .collect(),
        )
    }

    #[test]
    fn tier_selection() {
        let all = [(100, 10_000, 1), (100, 10_000, 60), (100, 10_000, 3600)];
        // many rows need the finest tier, few take a coarser one
        assert_eq!(plan_of(&all, None, 100, 10_000, 9000).unwrap()[0].0, 0);
        assert_eq!(plan_of(&all, None, 100, 10_000, 100).unwrap()[0].0, 1);
        assert_eq!(plan_of(&all, None, 100, 10_000, 1).unwrap()[0].0, 1);
        assert_eq!(plan_of(&all, Some(2), 100, 10_000, 9000).unwrap()[0].0, 2);
    }

    #[test]
    fn other_tiers_fill_head_and_tail() {
        let kept = [(5000, 10_000, 1), (1000, 9000, 60), (100, 8000, 3600)];
        assert_eq!(
            plan_of(&kept, None, 100, 10_000, 100).unwrap(),
            [(2, 100, 1000), (1, 1000, 9000), (0, 9000, 10_000)]
        );
        // a forced tier is read alone, and there is no plan outside its retention
        assert_eq!(
            plan_of(&kept, Some(0), 100, 10_000, 100).unwrap(),
            [(0, 5000, 10_000)]
        );
        assert_eq!(plan_of(&kept, Some(0), 100, 4000, 100), None);
    }
}
