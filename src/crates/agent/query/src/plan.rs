// SPDX-License-Identifier: GPL-3.0-or-later
//! Which tier answers which part of the window. C: `query-plan.c`.

use nd_base::{STORAGE_TIERS, Seconds};
use nd_storage::{Metric, Retention};

use crate::window::Window;

/// Stored points added around a plan, so that the edges can be interpolated.
const EXPAND_POINTS: i64 = 5;
/// Tiers are chosen for at least this many rows.
const MIN_POINTS: usize = 10;
/// Where tiers meet, a row is read from a finer one only if that costs no more points. It is enough for a day in
/// minutes. A coarser tier is then used only for rows of which it lacks little: it is behind by two of its points at
/// most, and those are 120 points of the finer one.
const MAX_ROW_POINTS: Seconds = 1500;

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

impl PlanEntry {
    /// Where the time of the part begins. `after` is the end of the first point, if the tier has nothing older.
    fn begins(&self, tiers: &Tiers) -> Seconds {
        usable(tiers, self.tier)
            .filter(|tier| tier.first == self.after)
            .map_or(self.after, |tier| self.after - tier.update_every)
    }
}

/// The parts in time order. There is one per tier at most.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    entries: [PlanEntry; STORAGE_TIERS],
    used: usize,
    /// The parts meet between two rows, so that each row has one tier.
    by_rows: bool,
}

impl Plan {
    pub fn entries(&self) -> &[PlanEntry] {
        self.entries.get(..self.used).unwrap_or_default()
    }

    /// About how many stored points the parts read.
    pub(crate) fn stored_points(&self, tiers: &Tiers) -> usize {
        let points = |part: &PlanEntry| {
            let tier = usable(tiers, part.tier)?;
            let kept = part.before.min(tier.last) - part.after.max(tier.first);
            usize::try_from(kept / tier.update_every).ok()
        };
        self.entries().iter().filter_map(points).sum()
    }

    fn push(&mut self, entry: PlanEntry) {
        if let Some(slot) = self.entries.get_mut(self.used) {
            *slot = entry;
            self.used += 1;
        }
    }

    /// Moves the ends of the parts to those of rows. A row in which parts meet goes to the one that has most of it.
    pub(crate) fn by_rows(&self, tiers: &Tiers, window: &Window) -> Self {
        let parts = self.entries();
        if parts.len() < 2 {
            return *self;
        }
        let width = window.update_every;
        let first_row = window.row_time(0) - width;
        let mut plan = Self {
            by_rows: true,
            ..Self::default()
        };
        let mut after = window.after;
        for (i, part) in parts.iter().enumerate() {
            let before = match parts.get(i + 1) {
                None => part.before,
                Some(next) => {
                    let meet = next
                        .begins(tiers)
                        .clamp(first_row, part.before.max(first_row));
                    let start = meet - (meet - first_row).rem_euclid(width);
                    let is_later = self.part_for_row(tiers, start, width) > i;
                    if is_later { start } else { start + width }
                }
            };
            // the storage can answer the time before its first point with empty ones, which would be read for nothing
            let from = if i == 0 { part.after } else { after };
            if after < before && from <= before {
                plan.push(PlanEntry {
                    after: from,
                    before,
                    ..*part
                });
                after = before;
            }
        }
        plan
    }

    /// Of the parts that meet in a row the one whose tier has most of it, the coarser if two have the same.
    fn part_for_row(&self, tiers: &Tiers, start: Seconds, width: Seconds) -> usize {
        let end = start + width;
        let mut best: Option<(usize, Seconds)> = None;
        for (i, part) in self.entries().iter().enumerate() {
            let Some(tier) = usable(tiers, part.tier) else {
                continue;
            };
            if part.begins(tiers) >= end || part.before <= start {
                continue;
            }
            let mut has = tier.last.min(end) - (tier.first - tier.update_every).max(start);
            if tier.last < end && has < tier.update_every {
                // its last point began in the row before, which used it
                has = 0;
            }
            let is_cheap = has / tier.update_every <= MAX_ROW_POINTS;
            if best.is_none_or(|(_, most)| has > most && is_cheap) {
                best = Some((i, has));
            }
        }
        best.map_or(self.used, |(i, _)| i)
    }

    /// The range to read for entry `i`: a few points more, more still where resolutions meet inside a row.
    pub(crate) fn expanded(&self, i: usize, tiers: &Tiers) -> Option<(Seconds, Seconds)> {
        let interval = |i: usize| {
            let entry = self.entries().get(i)?;
            Some(usable(tiers, entry.tier)?.update_every)
        };
        let neighbour = |i: usize| interval(i).filter(|_| !self.by_rows);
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
        let head = match i.checked_sub(1).and_then(neighbour) {
            Some(previous) => points(previous),
            None if entry.tier == 0 && i == 0 => 0,
            None => EXPAND_POINTS,
        };
        let tail = neighbour(i + 1).map_or(EXPAND_POINTS, points);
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
    fn a_row_goes_to_the_tier_that_has_most_of_it_if_that_is_cheap() {
        let cut = |kept: [(Seconds, Seconds, u32); 3], width, points| {
            let metrics = kept.map(|k| Kept(k.0, k.1));
            let mut tiers: Tiers = [None; STORAGE_TIERS];
            for (slot, (metric, k)) in tiers.iter_mut().zip(metrics.iter().zip(kept)) {
                *slot = Some(TierData::new(metric, k.2));
            }
            let window = Window {
                after: 360_001,
                before: 360_000 + width * points as Seconds,
                points,
                group: width as usize,
                granularity: 1,
                update_every: width,
                resampling_group: 1,
                resampling_divisor: 1.0,
                relative: false,
                now: 1_000_000,
            };
            let plan = build(&tiers, None, window.after, window.before, points).unwrap();
            let parts = plan.by_rows(&tiers, &window);
            let part = |e: &PlanEntry| (e.tier, e.after - 360_000, e.before - 360_000);
            parts.entries().iter().map(part).collect::<Vec<_>>()
        };
        let newest = |end: Seconds| {
            [
                (1, 360_000 + end, 1),
                (60, 360_000 + end / 60 * 60 - 60, 60),
                (3600, 360_000 + end / 3600 * 3600, 3600),
            ]
        };
        // the minutes end in the last row of five minutes, which costs 290 seconds
        assert_eq!(cut(newest(5990), 300, 20), [(1, 1, 5700), (0, 5700, 5990)]);
        // and with too many seconds in the row it stays with the minutes, although hours, minutes and seconds meet there
        assert_eq!(
            cut(newest(141_000), 14_400, 10),
            [(2, 1, 129_600), (1, 129_600, 144_000)]
        );
        // the seconds start inside the row 400-420, and the minutes have all of it
        let older = [
            (360_411, 366_000, 1),
            (60, 366_000, 60),
            (3600, 363_600, 3600),
        ];
        assert_eq!(cut(older, 20, 300), [(1, 1, 420), (0, 420, 6000)]);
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
