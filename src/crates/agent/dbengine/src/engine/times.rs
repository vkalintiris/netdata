// SPDX-License-Identifier: GPL-3.0-or-later
//! Which samples count at a time of the clock.

use std::num::NonZeroU32;

use nd_base::Seconds;

use crate::format::validate::latest_acceptable_time_s;

fn second(time: Seconds) -> u32 {
    u32::try_from(time.max(0)).unwrap_or(u32::MAX)
}

/// From the first sample to the last one. Both are zero when there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Period {
    first: u32,
    last: u32,
}

impl Period {
    pub fn new(first: Seconds, last: Seconds) -> Self {
        Self {
            first: second(first),
            last: second(last),
        }
    }

    pub fn is_empty(self) -> bool {
        self.first == 0
    }

    pub fn first(self) -> Seconds {
        self.first.into()
    }

    pub fn last(self) -> Seconds {
        self.last.into()
    }

    pub fn and(self, other: Self) -> Self {
        match (self.is_empty(), other.is_empty()) {
            (true, _) => other,
            (_, true) => self,
            _ => Self {
                first: self.first.min(other.first),
                last: self.last.max(other.last),
            },
        }
    }

    fn up_to(self, last: Seconds) -> Self {
        match self.first() > last {
            true => Self::default(),
            false => Self::new(self.first(), self.last().min(last)),
        }
    }

    fn from(self, first: Seconds) -> Self {
        match self.last() < first {
            true => Self::default(),
            false => Self::new(self.first().max(first), self.last()),
        }
    }

    /// The samples of a page up to `limit`, and those after it.
    pub fn split(self, step: u32, limit: Seconds) -> (Self, Self) {
        if self.last() <= limit {
            return (self, Self::default());
        }
        if self.first() > limit {
            return (Self::default(), self);
        }
        let step = Seconds::from(step.max(1));
        let last = limit - (limit - self.first()) % step;
        (self.up_to(last), self.from(last + step))
    }
}

/// When a metric has samples on disk, and what of it counts.
///
/// **Stored.** Every sample stays on disk with the time it was given, also when that is ahead of the clock. Nothing tells
/// a clock that was ahead then from one that is behind now, so nothing is dropped or changed because of its time.
///
/// **Read.** A reader sees what is stored up to a limit ([`limit`](Self::limit)): the clock and a second, or the last
/// sample of the collector that runs, if that is later, because a child may be ahead of its parent. Where pages overlap, the
/// one written later is served, and the others only outside of it (`choose` in `query.rs`). So that a page hides only what
/// its own samples replace, it has no gaps where there can be older ones (`store` in `collect.rs`). A metric that has nothing up
/// to the limit shows all with its own times: so it is known, and not taken for one that was just collected.
///
/// **Collected.** A collector goes on after the last sample that a reader saw when it began. It takes only what is newer
/// than its own last sample. When the clock was set back, here or at a child, whoever collects says so
/// (`Collector::restart_at`), and it goes on from there in a new page ([`set_back`](Self::set_back)): the engine does not
/// decide that, because all tiers of a chart must go on together. Only as long as a collector has stored nothing, it looks at
/// the clock again when that was set back since it began (`begin_again` in `collect.rs`), as if it began then.
///
/// **A clock that is corrected.** What it now reaches is seen, what is ahead of it now is not, in a run and over a restart
/// alike. Pages far ahead wait for their time, or for rotation, and change nothing for the others.
///
/// This type has two periods: `reached`, which was within the limit when it was last looked at, and `ahead`, in which all
/// other pages are. When the limit is before the end of the first or inside of the second, only the files know what is on
/// which side ([`unsure_from`](Self::unsure_from)); the next reader asks them ([`settle`](Self::settle)). With a clock that is
/// right this never happens. Who asks: readers `TierState::retention`, collectors `State::begin`, rotation
/// [`cut`](Self::cut).
///
/// **Given up.** A run with the clock behind covers older samples of the same times, because it was written later. After
/// samples of a time long ago, a tier seems to reach back to them, so what only coarser tiers have in between is not found.
/// With a clock that stays ahead for more than ten minutes, files go one by one as too old (`aging.rs`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Times {
    reached: Period,
    ahead: Period,
    /// The last sample of the collector that runs, at least 1.
    newest: Option<NonZeroU32>,
}

impl Times {
    /// The last second that a reader sees.
    pub fn limit(&self, clock: Seconds) -> Seconds {
        let newest = self.newest.map_or(0, |time| time.get().into());
        latest_acceptable_time_s(clock).max(newest)
    }

    /// What is on disk up to `limit`, and after it.
    pub fn split(&self, limit: Seconds) -> (Period, Period) {
        let all = self.on_disk();
        if self.unsure_from(limit).is_some() {
            return (all.up_to(limit), all.from(limit + 1));
        }
        if self.ahead.last() <= limit {
            return (all, Period::default());
        }
        (self.reached, self.ahead)
    }

    /// The time from which only the files know what [`split`](Self::split) asks for, if there is one.
    pub fn unsure_from(&self, limit: Seconds) -> Option<Seconds> {
        let is_inside = (self.ahead.first()..self.ahead.last()).contains(&limit);
        if self.reached.last() > limit {
            return Some(self.on_disk().first());
        }
        is_inside.then_some(self.ahead.first())
    }

    /// Learns anew what is there from `from` on. `pages` are the samples up to the limit and after it of all pages that end
    /// then or later.
    pub fn settle(&mut self, from: Seconds, pages: impl Iterator<Item = (Period, Period)>) {
        self.reached = self.reached.up_to(from - 1);
        self.ahead = self.ahead.up_to(from - 1);
        for (reached, ahead) in pages {
            self.reached = self.reached.and(reached);
            self.ahead = self.ahead.and(ahead);
        }
    }

    pub fn has_same_periods(&self, other: &Self) -> bool {
        (self.reached, self.ahead) == (other.reached, other.ahead)
    }

    /// A page is on disk, or all pages of a file.
    pub fn add(&mut self, pages: Period, clock: impl FnOnce() -> Seconds) {
        if pages.last() <= latest_acceptable_time_s(clock()) {
            self.reached = self.reached.and(pages);
        } else {
            self.ahead = self.ahead.and(pages);
        }
    }

    /// Whether these pages are later than all that are known. Those ahead of the clock are so only when there are no others.
    pub fn are_latest(&self, pages: Period, clock: Seconds) -> bool {
        let limit = self.limit(clock);
        let (reached, ahead) = self.split(limit);
        match pages.last() <= limit {
            true => pages.last() > reached.last(),
            false => reached.is_empty() && pages.last() > ahead.last(),
        }
    }

    /// Whether there can be samples on disk after `after` and before `before`. With a clock that is right there are none
    /// after the last sample of the collector.
    pub fn may_have_between(&self, after: Seconds, before: Seconds) -> bool {
        [self.reached, self.ahead]
            .iter()
            .any(|period| !period.is_empty() && period.last() > after && period.first() < before)
    }

    /// Rotation has left nothing before `first`, or nothing at all.
    pub fn cut(&mut self, first: Option<Seconds>) {
        let first = first.unwrap_or(Seconds::MAX);
        self.reached = self.reached.from(first);
        self.ahead = self.ahead.from(first);
    }

    /// Whether the end of a period can have been in a file that goes, whose last sample is at `gone`. With a clock that is
    /// right the end is in a later file.
    pub fn has_end_up_to(&self, gone: Seconds) -> bool {
        [self.reached, self.ahead]
            .iter()
            .any(|period| !period.is_empty() && period.last() <= gone)
    }

    pub fn is_collected(&self) -> bool {
        self.newest.is_some()
    }

    /// A collector has stored a sample, or begins after it.
    pub fn collected(&mut self, time: Seconds) {
        self.newest = Some(NonZeroU32::new(second(time)).unwrap_or(NonZeroU32::MIN));
    }

    pub fn end_collection(&mut self) {
        self.newest = None;
    }

    /// The clock was set back, and the collector goes on at `next`.
    pub fn set_back(&mut self, next: Seconds) {
        self.ahead = self.ahead.and(self.reached.from(next));
        self.reached = self.reached.up_to(next - 1);
        self.collected(next - 1);
    }

    /// Forgets what is on disk.
    pub fn clear(&mut self) {
        (self.reached, self.ahead) = Default::default();
    }

    pub fn on_disk(&self) -> Period {
        self.reached.and(self.ahead)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(reached: (Seconds, Seconds), ahead: (Seconds, Seconds)) -> Times {
        Times {
            reached: Period::new(reached.0, reached.1),
            ahead: Period::new(ahead.0, ahead.1),
            newest: None,
        }
    }

    #[test]
    fn a_page_is_split_between_two_samples() {
        let page = Period::new(100, 160);
        let split = |limit| page.split(20, limit);
        let none = Period::default();
        assert_eq!(split(99), (none, page));
        assert_eq!(split(100), (Period::new(100, 100), Period::new(120, 160)));
        assert_eq!(split(159), (Period::new(100, 140), Period::new(160, 160)));
        assert_eq!(split(160), (page, none));
    }

    #[test]
    fn the_files_are_asked_only_when_the_limit_is_inside() {
        let mixed = times((100, 200), (500, 600));
        let unsure = [199, 200, 499, 500, 599, 600].map(|limit| mixed.unsure_from(limit));
        let expected = [Some(100), None, None, Some(500), Some(500), None];
        assert_eq!(unsure, expected);
        assert_eq!(mixed.split(600).0, Period::new(100, 600));
    }

    #[test]
    fn a_clock_that_is_set_back_puts_the_rest_ahead() {
        let mut metric = times((100, 200), (0, 0));
        metric.collected(200);
        metric.set_back(150);
        assert!(metric.has_same_periods(&times((100, 149), (150, 200))));
        assert_eq!(metric.limit(10), 149);
        metric.set_back(50);
        assert!(metric.has_same_periods(&times((0, 0), (100, 200))));
        // rotation
        assert!(!metric.has_end_up_to(199) && metric.has_end_up_to(200));
        metric.cut(Some(120));
        assert!(metric.has_same_periods(&times((0, 0), (120, 200))));
        metric.cut(None);
        assert!(metric.on_disk().is_empty());
    }
}
