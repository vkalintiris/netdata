// SPDX-License-Identifier: GPL-3.0-or-later
//! The time window of the answer: from what was asked to the rows that are returned. Dashboards depend on the
//! alignment, so it follows C step by step (`query_target_calculate_window()`,
//! `rrdr_relative_window_to_absolute_query()`).

use nd_base::Seconds;
use nd_storage::Retention;

use crate::flags::Options;

/// A time within this distance of zero is relative.
const RELATIVE_MAX: Seconds = 3 * 365 * 86_400;
/// How far back a query may reach, and the longest resampling time.
const SPAN_MAX: Seconds = 10 * 365 * 86_400;
const DEFAULT_DURATION: Seconds = 600;
/// The most rows of one answer.
pub const MAX_POINTS: usize = 86_400;

fn is_relative(value: Seconds) -> bool {
    (-RELATIVE_MAX..=RELATIVE_MAX).contains(&value)
}

/// What was asked, made absolute. Selection uses it to drop metrics that have nothing in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeframe {
    pub after: Seconds,
    pub before: Seconds,
    /// The "now" of the query: one second before the clock.
    pub now: Seconds,
}

impl Timeframe {
    /// `before` is relative to now, `after` to `before`; 0 is relative too.
    pub fn new(after: Seconds, before: Seconds, clock: Seconds) -> Self {
        let now = clock.saturating_sub(1);
        let mut end = if is_relative(before) {
            now.saturating_sub(before.saturating_abs())
        } else {
            before
        };
        let mut start = if is_relative(after) {
            let span = if after == 0 {
                DEFAULT_DURATION
            } else {
                after.saturating_abs()
            };
            end.saturating_sub(span).saturating_add(1)
        } else {
            after
        };
        if start > end {
            std::mem::swap(&mut start, &mut end);
        }
        if end > now {
            let delta = end - now;
            end = now;
            start = start.saturating_sub(delta);
        }
        let (lowest, highest) = (
            now.saturating_sub(SPAN_MAX),
            now.saturating_add(365 * 86_400),
        );
        Self {
            after: start.clamp(lowest, highest),
            before: end.clamp(lowest, highest),
            now,
        }
    }

    pub(crate) fn matches_kept(&self, kept: Option<Retention>, update_every: Seconds) -> bool {
        kept.is_some_and(|kept| self.matches(kept.first, kept.last, update_every))
    }

    /// Whether data kept from `first` to `last` at this interval belongs to the query.
    pub fn matches(&self, first: Seconds, last: Seconds, update_every: Seconds) -> bool {
        let slack = update_every.saturating_mul(2);
        first.saturating_sub(slack) <= self.before && last.saturating_add(slack) >= self.after
    }
}

/// The rows of the answer. Row `i` ends at `after + update_every - granularity + i * update_every`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub after: Seconds,
    pub before: Seconds,
    pub points: usize,
    /// Database points per row.
    pub group: usize,
    /// Seconds per database point as the query counts them: the collection interval for natural points, else 1.
    pub granularity: Seconds,
    /// Seconds per row.
    pub update_every: Seconds,
    pub resampling_group: usize,
    pub resampling_divisor: f64,
    /// An end was relative or open, so the answer must not be cached.
    pub relative: bool,
    pub now: Seconds,
}

impl Window {
    pub fn row_time(&self, row: usize) -> Seconds {
        self.after + (self.update_every - self.granularity) + row as Seconds * self.update_every
    }
}

pub(crate) struct WindowRequest {
    pub after: Seconds,
    pub before: Seconds,
    pub points: usize,
    pub now: Seconds,
    pub resampling: Seconds,
    pub options: Options,
    /// `latest` with one point and an open end keeps the exact end of the data.
    pub latest: bool,
}

/// What the selected metrics have.
pub(crate) struct Database {
    pub kept: Option<Retention>,
    /// The shortest collection interval, 1 if unknown.
    pub update_every: Seconds,
    /// That of the forced tier, when it is not tier 0.
    pub tier_update_every: Option<Seconds>,
}

/// `None` when the numbers overflow.
pub(crate) fn calculate(request: &WindowRequest, db: &Database) -> Option<Window> {
    let mut points = request.points;
    let (mut after, mut before) = (request.after, request.before);
    let aligned = !request.options.contains(Options::UNALIGNED);
    let automatic = points == 0;
    let mut relative = is_relative(before) || is_relative(after);
    let natural = !request.options.contains(Options::VIRTUAL_POINTS)
        && (request.options.contains(Options::NATURAL_POINTS) || automatic || relative);
    let update_every = db.update_every.max(1);
    let mut before_is_db_end = false;

    if after == 0 || before == 0 {
        relative = true;
        if let Some(kept) = db.kept {
            if after == 0 {
                after = kept.first;
            }
            if before == 0 {
                before = kept.last;
                before_is_db_end = true;
            }
            if points == 0 {
                points = usize::try_from((kept.last - kept.first) / update_every).ok()?;
            }
        } else {
            let asked = Timeframe::new(request.after, request.before, request.now);
            (after, before) = (asked.after, asked.before);
            if after == before {
                after = before - update_every;
            }
            if points == 0 {
                points = usize::try_from((before - after) / update_every).ok()?;
            }
        }
    }
    if points == 0 {
        points = 600;
    }

    let timeframe = Timeframe::new(after, before, request.now);
    (after, before) = (timeframe.after, timeframe.before);

    let granularity = if natural {
        db.tier_update_every.unwrap_or(update_every).max(1)
    } else {
        1
    };
    before -= before % granularity;
    after -= after % granularity;

    if automatic {
        points = usize::try_from((before - after + 1) / granularity)
            .unwrap_or(0)
            .max(1);
    }

    let mut duration = before.checked_sub(after).filter(|d| *d >= 0)?;
    let resampling = request.resampling.clamp(0, SPAN_MAX);
    if resampling > duration {
        duration = resampling;
    }
    // extend into the past to whole resampling periods, unless almost nothing is missing
    if resampling > granularity && duration % resampling != 0 {
        let delta = duration % resampling;
        if delta > resampling / 10 {
            duration = duration.checked_add(resampling - delta)?;
        }
    }

    let mut units = duration / granularity;
    if duration % granularity == granularity - 1 {
        units = units.checked_add(1)?;
    }
    let available = usize::try_from(units).ok()?.max(1);
    points = points.min(available).min(MAX_POINTS);

    let mut group = (available / points).max(1);
    if available % points > points / 2 {
        group += 1;
    }
    let required =
        usize::try_from(duration / granularity + i64::from(duration % granularity != 0)).ok()?;
    if points
        .checked_mul(group)
        .is_some_and(|covered| covered < required)
    {
        points = available / group;
        if points * group < available {
            points += 1;
        }
        points = points.max(1);
    }

    let mut resampling_group = 1;
    if resampling > granularity {
        resampling_group =
            usize::try_from(resampling / granularity + i64::from(resampling % granularity != 0))
                .ok()?;
        group = group.max(resampling_group);
        if !group.is_multiple_of(resampling_group) {
            group = group.checked_add(resampling_group - group % resampling_group)?;
        }
    }

    let view = Seconds::try_from(group).ok()?.checked_mul(granularity)?;
    let resampling_divisor = if resampling > granularity {
        view as f64 / resampling as f64
    } else {
        1.0
    };

    let to_db_end = request.latest && request.points == 1 && request.before == 0;
    let db_end = db.kept.filter(|_| to_db_end).map(|kept| kept.last);
    if let Some(end) = db_end {
        before = end;
    }

    if aligned && db_end.is_none() && before % view != 0 {
        let off = before % view;
        before = if before_is_db_end {
            before.checked_sub(off)?
        } else if off > 0 {
            before.checked_add(view - off)?
        } else {
            before.checked_add(view)?.checked_sub(off)?
        };
    }

    let span = Seconds::try_from(points - 1)
        .ok()?
        .checked_mul(view)?
        .checked_add(view - granularity)?;
    let after = before.checked_sub(span)?;
    after.checked_sub(granularity)?;

    Some(Window {
        after,
        before,
        points,
        group,
        granularity,
        update_every: view,
        resampling_group,
        resampling_divisor,
        relative,
        now: timeframe.now,
    })
}
