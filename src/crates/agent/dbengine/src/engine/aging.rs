// SPDX-License-Identifier: GPL-3.0-or-later
//! When a file may be deleted because it is too old.
//!
//! Only the clock says how old a file is, and the clock can be wrong: for a minute after a boot, or for as long as nobody
//! notices. So [`Aging`] waits after a start, and after each step of the clock, and then deletes slowly.

use std::time::Duration;

use nd_base::Seconds;

/// Many machines have the right time only some time after a boot, and what sets a clock wrong often sets it right soon.
const SETTLING: Duration = Duration::from_secs(600);
/// Clocks that are only made faster or slower never differ by this much between two looks.
const STEP: Seconds = 60;
/// Of n files one goes each `WHOLE / n`. So a clock that is wrong for a minute more than `SETTLING` costs one file, or a
/// hundredth of the history when it is in thousands of small ones. And a shorter retention is there in hours: half of the
/// files go in an hour and a half, 13 of 14 in little more than five.
///
/// Deletion must be faster than collection. That fills one of the n files each `retention / n`, so a retention of less than
/// four hours takes half of itself for `WHOLE`.
const WHOLE: Seconds = 2 * 3600;

/// What a look may make up for. The files are looked at each minute, and after each write.
const MAX_BEHIND: Duration = Duration::from_secs(120);

/// A look at both clocks: the time since the start, and that of the system.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub(crate) uptime: Duration,
    pub(crate) clock: Seconds,
}

#[derive(Debug, Default)]
pub struct Aging {
    last: Option<Look>,
    /// From when on the time counts that this look can use.
    before: Duration,
    /// The clock runs without a step since then.
    steady_since: Duration,
    /// When the next file may go.
    next: Duration,
}

impl Aging {
    /// Call it before each time that files are looked at.
    pub fn look(&mut self, now: Look) {
        let Some(last) = self.last.replace(now) else {
            // the clock may have been set since the engine was opened
            self.steady_since = now.uptime;
            return;
        };
        self.before = last.uptime.max(now.uptime.saturating_sub(MAX_BEHIND));
        let passed = now.uptime.saturating_sub(last.uptime).as_secs();
        let passed = Seconds::try_from(passed).unwrap_or(Seconds::MAX);
        if (now.clock - last.clock).abs_diff(passed) > STEP.unsigned_abs() {
            self.steady_since = now.uptime;
        }
    }

    /// Whether one of `files` may go now for being older than `retention`. It then counts as gone.
    pub fn take(&mut self, files: usize, retention: Seconds) -> bool {
        let now = self.last.map_or(Duration::ZERO, |last| last.uptime);
        if now.saturating_sub(self.steady_since) < SETTLING || now < self.next {
            return false;
        }
        let whole = WHOLE.min(retention / 2).max(0).unsigned_abs();
        let files = u32::try_from(files.max(1)).unwrap_or(u32::MAX);
        // the time since the last look counts: many small files go at one look
        self.next = self.next.max(self.before) + Duration::from_secs(whole) / files;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Seconds = 86_400;

    /// Looks each minute for so many minutes, with the clock `offset` ahead, and returns how many of `files` go.
    fn minutes(aging: &mut Aging, at: &mut u64, count: u64, offset: Seconds, files: &mut usize) {
        for _ in 0..count {
            *at += 60;
            aging.look(Look {
                uptime: Duration::from_secs(*at),
                clock: 1_800_000_000 + *at as Seconds + offset,
            });
            while *files > 2 && aging.take(*files, 14 * DAY) {
                *files -= 1;
            }
        }
    }

    #[test]
    fn a_clock_that_is_wrong_for_a_moment_costs_nothing() {
        for all in [3, 35, 5000] {
            let (mut aging, mut at, mut files) = (Aging::default(), 0, all);
            // the wrong clock of a boot, the right one, a step in the run, and the right one again
            for offset in [0, 365 * DAY, 0, -DAY, 365 * DAY, 0] {
                minutes(&mut aging, &mut at, 10, offset, &mut files);
                assert_eq!(files, all);
            }
            // eleven minutes are more than a moment
            minutes(&mut aging, &mut at, 11, 7 * DAY, &mut files);
            assert!(
                files < all && all - files <= 1 + all / 50,
                "{files} of {all}"
            );
        }
    }

    #[test]
    fn a_shorter_retention_is_there_in_hours() {
        for all in [35, 100, 5000] {
            let (mut aging, mut at, mut files) = (Aging::default(), 0, all);
            minutes(&mut aging, &mut at, 100, 0, &mut files);
            assert!(
                (all * 2 / 5..all * 3 / 5).contains(&files),
                "{files} of {all}"
            );
            minutes(&mut aging, &mut at, 230, 0, &mut files);
            assert!(files <= all / 14 + 2, "{files} of {all}");
        }
    }

    #[test]
    fn a_short_retention_is_kept_up_with() {
        // ten files for an hour: each is full after six minutes
        let mut aging = Aging::default();
        let mut gone = 0;
        for minute in 0..=610 {
            let uptime = Duration::from_secs(minute * 60);
            let clock = minute as Seconds * 60;
            aging.look(Look { uptime, clock });
            gone += u64::from(aging.take(10, 3600));
        }
        assert!(gone >= 100, "{gone}");
    }
}
