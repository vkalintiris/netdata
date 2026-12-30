// SPDX-License-Identifier: GPL-3.0-or-later
//! The points of one metric in time order, over all parts of its plan. It knows the row that is being filled only to
//! change parts in time and to say how long nothing was stored.

use nd_base::{STORAGE_TIERS, Seconds, StoragePoint};
use nd_storage::Cursor;
use nd_timegroup::{PointMode, TierFetch};

use super::Settings;
use crate::plan::{Plan, PlanEntry, Tiers};

pub(super) const BATCH: usize = 64;
/// A storage that returns so many points in sequence that end no later than the one before is not asked further.
const MAX_REPEATED: usize = 100;
/// Rows in sequence without anything left to read, after which the metric is over.
const MAX_ENDED: usize = 10;

/// What one part of the plan reads.
pub(crate) struct Stream {
    cursor: Box<dyn Cursor>,
    points: Box<[StoragePoint; BATCH]>,
    len: usize,
    at: usize,
}

impl Stream {
    pub(super) fn new(cursor: Box<dyn Cursor>, buffer: Box<[StoragePoint; BATCH]>) -> Self {
        Self {
            cursor,
            points: buffer,
            len: 0,
            at: 0,
        }
    }

    fn next(&mut self) -> Option<StoragePoint> {
        if self.at == self.len {
            self.len = self.cursor.next_batch(&mut self.points[..]);
            self.at = 0;
        }
        if self.at >= self.len {
            return None;
        }
        let point = self.points.get(self.at).copied();
        self.at += 1;
        point
    }
}

/// A stored point, or the time since the last one when there are no more.
#[derive(Clone, Copy)]
pub(super) struct Point {
    /// Its end is earlier than in the storage if a finer tier goes on inside of it.
    pub stored: StoragePoint,
    /// What the query takes of it; NaN when there is nothing.
    pub value: f64,
    pub cadence: Seconds,
    pub tier: usize,
    /// It is not a point, but time for which nothing is stored.
    pub missing: bool,
    /// No other point is for rows that end up to here: its own end, or the start of the next if that is earlier.
    pub until: Seconds,
    pub given: bool,
}

impl Point {
    pub fn start(&self) -> Seconds {
        self.stored.start_time
    }

    pub fn end(&self) -> Seconds {
        self.stored.end_time
    }
}

/// The part of the total of a point that falls into the seconds after `from` up to `to`; NaN if none do.
pub(super) fn total_in(stored: &StoragePoint, total: f64, from: Seconds, to: Seconds) -> f64 {
    let (start, end) = (stored.start_time.max(from), stored.end_time.min(to));
    if end <= start {
        f64::NAN
    } else if (start, end) == (stored.start_time, stored.end_time) {
        total
    } else {
        total * (end - start) as f64 / (stored.end_time - stored.start_time) as f64
    }
}

pub(super) struct Points<'s, 'a> {
    settings: &'s Settings,
    stored_as_rate: bool,
    plan: Plan,
    tiers: &'s Tiers<'a>,
    streams: [Option<Stream>; STORAGE_TIERS],
    /// The part of the plan that is read.
    part: usize,
    tier: usize,
    /// A point that ends here or later is the last one of its part.
    part_ends: Seconds,
    /// The row ends after the part, but the next one does not answer it.
    keeps_row: bool,
    /// The last search for a later part found one.
    more_parts: bool,
    /// The first point of the next part, which is read with the last one of the part before.
    ahead: Option<Point>,
    /// Points since a later part was looked for. Only the first may end before the last one of the part before.
    since_switch: usize,
    row_end: Seconds,
    /// The end of the last point.
    end: Seconds,
    cadence: Seconds,
    /// Where the time without points started, when there are no more.
    missing_from: Option<Seconds>,
    /// Rows in sequence that found nothing to read.
    ended: usize,
    pub read: [u64; STORAGE_TIERS],
}

impl<'s, 'a> Points<'s, 'a> {
    pub fn new(
        settings: &'s Settings,
        plan: Plan,
        streams: [Option<Stream>; STORAGE_TIERS],
        tiers: &'s Tiers<'a>,
        stored_as_rate: bool,
    ) -> Self {
        let mut points = Self {
            settings,
            stored_as_rate,
            plan,
            tiers,
            streams,
            part: 0,
            tier: 0,
            part_ends: 0,
            keeps_row: false,
            more_parts: true,
            ahead: None,
            since_switch: 0,
            row_end: 0,
            end: 0,
            cadence: 0,
            missing_from: None,
            ended: 0,
            read: [0; STORAGE_TIERS],
        };
        points.open(0);
        points
    }

    pub fn into_buffers(self) -> impl Iterator<Item = Box<[StoragePoint; BATCH]>> {
        // the cursors stay open until the metric ends, so that all buffers come back
        self.streams.into_iter().flatten().map(|s| s.points)
    }

    /// Nothing was left to read for some rows, and no later part can change that.
    pub fn are_over(&self) -> bool {
        self.ended > MAX_ENDED && !(self.more_parts && self.part + 1 < self.plan.entries().len())
    }

    /// The rows go on to the one that ends at `end`.
    #[inline]
    pub fn start_row(&mut self, end: Seconds) {
        self.row_end = end;
        if !self.settings.joins_tiers && end >= self.part_ends {
            self.choose_part();
        }
    }

    /// The row takes one tier and does not end before the part does: goes to a later part if that has more of the row.
    #[inline(never)]
    fn choose_part(&mut self) {
        while self.row_end >= self.part_ends {
            // the row before had the last point already, although it may end in this one
            let left = self.seconds_of_row(self.part, self.end);
            let later = self.later_part();
            self.keeps_row = later.is_some_and(|(part, _)| self.seconds_of_row(part, 0) < left);
            if self.keeps_row {
                return;
            }
            self.since_switch = 0;
            self.more_parts = self.switch();
            if !self.more_parts {
                return;
            }
        }
    }

    /// How much of the row after `from` the tier of a part has, as far as the plan reads it.
    fn seconds_of_row(&self, part: usize, from: Seconds) -> Seconds {
        let entry = self.plan.entries().get(part);
        let tier = entry.and_then(|entry| self.tiers.get(entry.tier).copied().flatten());
        let (Some(entry), Some(tier)) = (entry, tier) else {
            return 0;
        };
        let (Some(kept), Some((read, _))) = (tier.kept, self.plan.expanded(part, self.tiers))
        else {
            return 0;
        };
        let first = read.max(kept.first - tier.update_every);
        let last = entry.before.min(kept.last).min(self.row_end);
        (last - first.max(from).max(self.row_start())).max(0)
    }

    /// The next point; when there is none, the time without points up to the end of the row.
    #[inline]
    pub fn next(&mut self) -> Point {
        let last_end = self.end;
        for repeated in 1.. {
            let Some(mut point) = self.next_joined() else {
                break;
            };
            self.ended = 0;
            self.missing_from = None;
            self.cadence = point.cadence;
            self.end = point.end();
            let advances = self.since_switch <= 1 || self.end > last_end;
            if advances || repeated == MAX_REPEATED {
                self.leave_to_rows_before(&mut point);
                if !advances {
                    // the row must end, so that the metric does
                    self.end = self.row_end;
                    point.stored.end_time = self.end;
                }
                point.until = match &self.ahead {
                    Some(next) if next.start() >= self.row_end => next.start().min(self.end),
                    _ => self.end,
                };
                return point;
            }
        }
        self.missing()
    }

    fn missing(&mut self) -> Point {
        self.ended += 1;
        let start_time = *self.missing_from.get_or_insert(self.end);
        self.end = self.row_end;
        if self.cadence == 0 {
            self.cadence = self.interval(self.tier);
        }
        Point {
            stored: StoragePoint {
                start_time,
                end_time: self.end,
                ..StoragePoint::UNSET
            },
            value: f64::NAN,
            cadence: self.cadence,
            tier: 0,
            missing: true,
            until: self.end,
            given: false,
        }
    }

    fn value_of(&self, stored: &StoragePoint) -> f64 {
        if stored.count == 0 || !stored.sum.is_finite() {
            return f64::NAN;
        }
        let count = f64::from(stored.count);
        if self.settings.anomaly_bit {
            return f64::from(stored.anomaly_count) * 100.0 / count;
        }
        match self.settings.fetch {
            TierFetch::Average => stored.sum / count,
            TierFetch::Min => stored.min,
            TierFetch::Max => stored.max,
            // the sum of rates over their time is a volume
            TierFetch::Sum if self.stored_as_rate => {
                stored.sum * ((stored.end_time - stored.start_time) as f64 / count)
            }
            TierFetch::Sum => stored.sum,
        }
    }

    /// Of a total that ends in the row and began before it, takes off what is older than the row: another tier
    /// answered that.
    fn leave_to_rows_before(&self, point: &mut Point) {
        if self.settings.mode == PointMode::Total && point.end() < self.row_end {
            let row_start = self.row_start();
            if point.start() < row_start {
                point.value = total_in(&point.stored, point.value, row_start, self.row_end);
            }
        }
    }

    /// The next point as it is stored, but for the join of two parts.
    #[inline]
    fn next_joined(&mut self) -> Option<Point> {
        let point = match self.ahead {
            Some(point) => {
                self.ahead = None;
                self.since_switch = 1;
                point
            }
            None => {
                let point = match self.read() {
                    Some(point) => point,
                    None => self.read_later_part()?,
                };
                self.since_switch += 1;
                point
            }
        };
        let is_last = point.end() >= self.part_ends;
        if !is_last || (self.keeps_row && point.end() <= self.row_end) {
            Some(point)
        } else {
            Some(self.join(point))
        }
    }

    /// The first point of the next part that has one, when this part ended before its time.
    #[inline(never)]
    fn read_later_part(&mut self) -> Option<Point> {
        while self.settings.joins_tiers && self.switch() {
            self.since_switch = 0;
            if let Some(point) = self.read_after_last() {
                return Some(point);
            }
        }
        None
    }

    /// The next point of a part that was just opened. Where seconds are counted, without those that the last point had.
    fn read_after_last(&mut self) -> Option<Point> {
        let mut point = self.read()?;
        if self.counts_seconds() && point.start() < self.end {
            while point.end() <= self.end {
                point = self.read()?;
            }
            let end = point.end();
            self.keep(&mut point, self.end, end);
        }
        Some(point)
    }

    /// Joins the last point of a part with the first one of the next. Returns the one that comes first.
    #[inline(never)]
    fn join(&mut self, mut last: Point) -> Point {
        self.more_parts = self.switch();
        if !self.more_parts {
            return last;
        }
        let Some(next) = self.read_after_last() else {
            return last;
        };
        // where values are lines from point to point an overlap does no harm, and the coarse point stays whole
        let counts_seconds = self.counts_seconds();
        let overlaps = next.tier < last.tier && next.start() < last.end();
        let replaces = overlaps && (counts_seconds || self.settings.joins_tiers);
        if next.start() < last.start() || (replaces && next.start() == last.start()) {
            return next;
        }
        if overlaps && counts_seconds {
            let start = last.start();
            self.keep(&mut last, start, next.start());
        }
        self.ahead = Some(next);
        last
    }

    fn counts_seconds(&self) -> bool {
        self.settings.mode == PointMode::Total || self.settings.grouping.is_condition()
    }

    /// Leaves of a point only the seconds after `from` up to `to`.
    fn keep(&self, point: &mut Point, from: Seconds, to: Seconds) {
        let stored = &mut point.stored;
        let whole = stored.end_time - stored.start_time;
        (stored.start_time, stored.end_time) =
            (stored.start_time.max(from), stored.end_time.min(to));
        if self.settings.mode == PointMode::Total {
            point.value = if self.stored_as_rate {
                self.value_of(stored)
            } else {
                point.value * ((stored.end_time - stored.start_time) as f64 / whole as f64)
            };
        }
    }

    #[inline]
    fn read(&mut self) -> Option<Point> {
        let tier = self.tier;
        let mut stored = self.streams.get_mut(self.part)?.as_mut()?.next()?;
        if let Some(read) = self.read.get_mut(tier) {
            *read += 1;
        }
        if self.settings.absolute {
            make_positive(&mut stored);
        }
        if stored.start_time >= stored.end_time {
            stored.start_time = stored.end_time - self.interval(tier);
        }
        Some(Point {
            stored,
            value: self.value_of(&stored),
            cadence: stored.end_time - stored.start_time,
            tier,
            missing: false,
            until: stored.end_time,
            given: false,
        })
    }

    fn interval(&self, tier: usize) -> Seconds {
        let tier = self.tiers.get(tier).copied().flatten();
        tier.map_or(1, |tier| tier.update_every.max(1))
    }

    fn row_start(&self) -> Seconds {
        self.row_end - self.settings.window.update_every
    }

    /// The next part that has something for the row and after the last point.
    fn later_part(&self) -> Option<(usize, &PlanEntry)> {
        let position = self.row_start().max(self.end);
        let mut later = self.plan.entries().iter().enumerate().skip(self.part + 1);
        later.find(|(_, entry)| position < entry.before)
    }

    /// Goes to the next part. False when there is none.
    fn switch(&mut self) -> bool {
        let later = self.later_part().map(|(part, _)| part);
        match later {
            Some(part) => self.open(part),
            None => self.part_ends = self.settings.window.before,
        }
        later.is_some()
    }

    fn open(&mut self, part: usize) {
        self.part = part;
        let entries = self.plan.entries();
        self.keeps_row = false;
        if let Some(entry) = entries.get(part) {
            self.tier = entry.tier;
            let next = entries.get(part + 1).map_or(entry.before, |e| e.after);
            self.part_ends = entry.before.min(next);
        }
    }
}

fn make_positive(point: &mut StoragePoint) {
    if point.count != 0 && point.sum.is_finite() {
        (point.sum, point.min, point.max) = (point.sum.abs(), point.min.abs(), point.max.abs());
        if point.min > point.max {
            std::mem::swap(&mut point.min, &mut point.max);
        }
    }
}
