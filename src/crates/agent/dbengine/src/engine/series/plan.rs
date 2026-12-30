// SPDX-License-Identifier: GPL-3.0-or-later
//! Which tier serves which part of a range.

use nd_base::{STORAGE_TIERS, Seconds};

/// The largest number of spans of a series.
pub(crate) const MAX_SPANS: usize = 2 * STORAGE_TIERS - 1;

/// What a tier has of the metric.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stored {
    pub(crate) first: Seconds,
    pub(crate) last: Seconds,
    /// The seconds from one sample to the next, at least 1.
    pub(crate) cadence: u32,
}

/// A part of the range that one tier serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub first: Seconds,
    pub last: Seconds,
    pub tier: usize,
    pub cadence: u32,
    /// The last sample of this span ends so many seconds after `last`, in the finer span that follows, and stands for that
    /// time if it has a value. Only counters have this: the finer tier can lack the increments between the two.
    pub boundary: u32,
    /// The last second that the tier has.
    pub stored_to: Seconds,
}

impl Span {
    /// The end of its last sample.
    pub(crate) fn reach(&self) -> Seconds {
        self.last + Seconds::from(self.boundary)
    }
}

/// The finest tier that has a time serves it.
pub fn finest(tiers: &[Option<Stored>], first: Seconds, last: Seconds) -> Vec<Span> {
    let stored = || {
        tiers
            .iter()
            .enumerate()
            .filter_map(|(tier, stored)| stored.map(|stored| (tier, stored)))
    };
    let mut spans = Vec::new();
    let mut next = first.max(1);
    while next <= last {
        let Some((tier, owner)) = stored().find(|(_, s)| (s.first..=s.last).contains(&next)) else {
            // nothing here: on to where some tier starts
            let later = stored().map(|(_, s)| s.first).filter(|&f| f > next).min();
            match later {
                Some(first) if first <= last => next = first,
                _ => break,
            }
            continue;
        };
        let finer = stored()
            .take_while(|(t, _)| *t < tier)
            .map(|(_, s)| s.first - 1)
            .filter(|&end| end >= next)
            .min();
        let end = last.min(owner.last).min(finer.unwrap_or(last));
        spans.push(Span {
            first: next,
            last: end,
            tier,
            cadence: owner.cadence,
            boundary: 0,
            stored_to: owner.last,
        });
        next = end + 1;
    }
    spans
}

/// Lets the coarsest tier that is fine enough serve what it has. Returns the new spans and which of them is the coarse one,
/// or `None` when the finest data must do. `needed` is the last time that is needed, and `fine_tail` lets finer tiers serve
/// what the coarse one does not have yet.
pub fn coarsen(
    tiers: &[Option<Stored>],
    spans: &[Span],
    max_cadence: u32,
    needed: Seconds,
    fine_tail: bool,
) -> Option<(Vec<Span>, usize)> {
    let first = spans.first()?.first;
    let last = needed.min(spans.last()?.last);
    if first > last {
        return None;
    }
    let finest = tiers.first().copied().flatten().map_or(1, |s| s.cadence);
    let has_enough = |stored: &Stored| {
        // a sample of a coarse tier is stored only when the first one of the next interval arrives
        let interval = Seconds::from(stored.cadence);
        let collected = (last - interval.min(finest.into())).max(0);
        stored.first <= last
            && stored.last >= first
            && stored.last >= collected - collected % interval - interval
    };
    let (tier, best) = tiers
        .iter()
        .enumerate()
        .filter_map(|(tier, stored)| stored.map(|stored| (tier, stored)))
        .filter(|(_, stored)| stored.cadence <= max_cadence && has_enough(stored))
        // of tiers with the same cadence, the finer
        .rev()
        .max_by_key(|(_, stored)| stored.cadence)?;
    if tier == 0 {
        return None;
    }

    // the first coarse sample stands for its whole interval
    let older = best.first - Seconds::from(best.cadence);
    let mut chosen: Vec<Span> = spans
        .iter()
        .filter(|span| older > first && span.first <= older)
        .map(|span| Span {
            last: span.last.min(older),
            ..*span
        })
        .collect();
    let coarse = chosen.len();
    let end = last.min(best.last);
    chosen.push(Span {
        first: first.max(best.first),
        last: end,
        tier,
        cadence: best.cadence,
        boundary: 0,
        stored_to: best.last,
    });
    if fine_tail && end < last {
        chosen.extend(
            spans
                .iter()
                .filter(|span| span.last > end && span.first <= last && span.cadence < best.cadence)
                .map(|span| Span {
                    first: span.first.max(end + 1),
                    last: span.last.min(last),
                    ..*span
                }),
        );
    }
    // the caller may have room for no more
    (chosen.len() <= MAX_SPANS).then_some((chosen, coarse))
}

/// Where a counter goes from a coarse tier to a finer one inside of a coarse interval, the coarse sample serves it to its end.
pub fn reserve_boundaries(tiers: &[Option<Stored>], spans: &mut [Span]) {
    for i in 1..spans.len() {
        let [old, recent] = &mut spans[i - 1..=i] else {
            continue;
        };
        let stored = |span: &Span| tiers.get(span.tier).copied().flatten();
        let (Some(coarse), Some(fine)) = (stored(old), stored(recent)) else {
            continue;
        };
        let (interval, step) = (Seconds::from(coarse.cadence), Seconds::from(fine.cadence));
        if old.tier <= recent.tier
            || recent.first != fine.first
            || interval <= step
            || interval % step != 0
            || recent.first % step != 0
        {
            continue;
        }
        let lower = recent.first - step;
        if lower <= 0 || lower % interval == 0 || old.last < lower {
            continue;
        }
        let end = lower + interval - lower % interval;
        if end >= recent.first && end > old.last && end <= recent.last && end <= coarse.last {
            old.boundary = (end - old.last) as u32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(first: Seconds, last: Seconds, cadence: u32) -> Option<Stored> {
        Some(Stored {
            first,
            last,
            cadence,
        })
    }

    fn parts(spans: &[Span]) -> Vec<(usize, Seconds, Seconds)> {
        spans.iter().map(|s| (s.tier, s.first, s.last)).collect()
    }

    #[test]
    fn the_finest_tier_wins() {
        let tiers = [
            stored(500, 1000, 1),
            stored(200, 980, 60),
            stored(100, 900, 600),
        ];
        let expected = [(2, 100, 199), (1, 200, 499), (0, 500, 1000)];
        assert_eq!(parts(&finest(&tiers, 1, 5000)), expected);
        assert_eq!(
            parts(&finest(&tiers, 300, 600)),
            [(1, 300, 499), (0, 500, 600)]
        );
        assert_eq!(finest(&tiers, 1001, 5000), []);
        // a hole that no tier fills
        let tiers = [stored(500, 1000, 1), None, stored(100, 200, 600)];
        assert_eq!(
            parts(&finest(&tiers, 0, 700)),
            [(2, 100, 200), (0, 500, 700)]
        );
    }

    #[test]
    fn a_coarse_tier_serves_what_it_has() {
        let tiers = [
            stored(5000, 10_000, 1),
            stored(1020, 9960, 60),
            stored(3600, 7200, 3600),
        ];
        let spans = finest(&tiers, 1, 10_000);
        let coarse = |max, needed, tail| {
            coarsen(&tiers, &spans, max, needed, tail).map(|(spans, _)| parts(&spans))
        };
        assert_eq!(coarse(59, 10_000, true), None);
        let whole = vec![(1, 1020, 9960), (0, 9961, 10_000)];
        assert_eq!(coarse(60, 10_000, true), Some(whole.clone()));
        assert_eq!(coarse(60, 10_000, false), Some(whole[..1].to_vec()));
        // the coarsest lags behind, but not by more than it may
        let hourly = vec![(2, 3600, 7200), (0, 7201, 10_000)];
        assert_eq!(coarse(3600, 10_000, true), Some(hourly));
        assert_eq!(coarse(3600, 7000, true), Some(vec![(2, 3600, 7000)]));
    }

    #[test]
    fn a_counter_takes_the_last_coarse_sample_whole() {
        let tiers = [stored(55, 100, 1), stored(10, 90, 10)];
        let mut spans = finest(&tiers, 1, 100);
        reserve_boundaries(&tiers, &mut spans);
        assert_eq!((spans[0].last, spans[0].reach()), (54, 60));
        // the finer tier starts with the interval
        let tiers = [stored(51, 100, 1), stored(10, 90, 10)];
        let mut spans = finest(&tiers, 1, 100);
        reserve_boundaries(&tiers, &mut spans);
        assert_eq!(spans[0].boundary, 0);
    }
}
