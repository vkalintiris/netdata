// SPDX-License-Identifier: GPL-3.0-or-later
//! The points of one metric in time order, over the parts of one segment. It knows the row that is being filled only to
//! change parts in time and to say how long nothing was stored.

use nd_base::{Seconds, StoragePoint};
use nd_storage::Cursor;
use nd_timegroup::{PointMode, TierFetch};

use super::Settings;
use super::rows::Previous;
use crate::plan::{PlanEntry, Tiers};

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
    absolute: bool,
    /// How many points were taken.
    pub read: u64,
}

impl Stream {
    pub(super) fn new(
        cursor: Box<dyn Cursor>,
        buffer: Box<[StoragePoint; BATCH]>,
        absolute: bool,
    ) -> Self {
        Self {
            cursor,
            points: buffer,
            len: 0,
            at: 0,
            absolute,
            read: 0,
        }
    }

    pub(super) fn into_buffer(self) -> Box<[StoragePoint; BATCH]> {
        self.points
    }

    /// The points that were read and not taken yet; none at the end.
    #[inline]
    fn waiting(&mut self) -> &[StoragePoint] {
        if self.at == self.len {
            self.read_batch();
        }
        self.points.get(self.at..self.len).unwrap_or_default()
    }

    #[inline(never)]
    fn read_batch(&mut self) {
        self.len = self.cursor.next_batch(&mut self.points[..]).min(BATCH);
        self.at = 0;
        if self.absolute {
            self.points
                .iter_mut()
                .take(self.len)
                .for_each(make_positive);
        }
    }

    fn next(&mut self) -> Option<StoragePoint> {
        match self.waiting() {
            [] => None,
            _ => self.take(1).first().copied(),
        }
    }

    /// Takes the first `count` of those that wait.
    #[inline]
    fn take(&mut self, count: usize) -> &[StoragePoint] {
        let from = self.at;
        self.at += count;
        self.read += count as u64;
        self.points.get(from..self.at).unwrap_or_default()
    }
}

/// How the query makes a value of a stored point.
#[derive(Clone, Copy)]
pub(super) struct Worth {
    anomaly_bit: bool,
    fetch: TierFetch,
    stored_as_rate: bool,
}

impl Worth {
    /// NaN when there is nothing.
    #[inline]
    fn of(self, stored: &StoragePoint) -> f64 {
        if stored.count == 0 || !stored.sum.is_finite() {
            return f64::NAN;
        }
        let count = f64::from(stored.count);
        if self.anomaly_bit {
            return f64::from(stored.anomaly_count) * 100.0 / count;
        }
        match self.fetch {
            // all samples of tier 0; a division would cost as much as all else here
            TierFetch::Average if stored.count == 1 => stored.sum,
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
}

/// Points in sequence that belong to one row alone, as they are stored.
#[derive(Clone, Copy)]
pub(super) struct Run<'a> {
    pub stored: &'a [StoragePoint],
    pub tier: usize,
    worth: Worth,
}

impl<'a> Run<'a> {
    /// The points that end inside the row, and the one that ends with it, if it was reached.
    #[inline]
    pub fn split_end(self, row_end: Seconds) -> (Self, Option<&'a StoragePoint>) {
        match self.stored.split_last() {
            Some((last, stored)) if last.end_time == row_end => {
                (Self { stored, ..self }, Some(last))
            }
            _ => (self, None),
        }
    }

    #[inline]
    pub fn value_of(&self, stored: &StoragePoint) -> f64 {
        self.worth.of(stored)
    }

    /// Its last point, where the next line starts.
    pub fn as_previous(&self) -> Option<Previous> {
        self.stored.last().map(|last| Previous {
            end: last.end_time,
            value: self.value_of(last),
        })
    }

    #[inline]
    pub fn point(&self, stored: &StoragePoint) -> Point {
        Point {
            stored: *stored,
            value: self.value_of(stored),
            cadence: stored.end_time - stored.start_time,
            tier: self.tier,
            missing: false,
            given: false,
        }
    }
}

/// The metric, and what the query wants of it.
#[derive(Clone, Copy)]
pub(super) struct Source<'s, 'a> {
    pub settings: &'s Settings,
    pub tiers: &'s Tiers<'a>,
    pub stored_as_rate: bool,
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
    /// A row had some of it already, maybe from another tier.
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

/// The points of one segment: of one part, or of all parts if rows can join them.
pub(super) struct Points<'s, 'a> {
    settings: &'s Settings,
    worth: Worth,
    tiers: &'s Tiers<'a>,
    parts: &'s [PlanEntry],
    streams: &'s mut [Option<Stream>],
    /// The rows up to here are of the segment before. This tier would have used a point that goes over it for them.
    starts: Seconds,
    /// The part that is read.
    part: usize,
    tier: usize,
    /// A point that ends here or later is the last one of its part.
    part_ends: Seconds,
    /// The first point of the next part, which is read with the last one of the part before.
    ahead: Option<Point>,
    row_end: Seconds,
    /// The end of the last point.
    end: Seconds,
    cadence: Seconds,
    /// Where the time without points started, when there are no more.
    missing_from: Option<Seconds>,
    /// Rows in sequence that found nothing to read.
    ended: usize,
}

impl<'s, 'a> Points<'s, 'a> {
    pub fn new(
        source: Source<'s, 'a>,
        parts: &'s [PlanEntry],
        streams: &'s mut [Option<Stream>],
        starts: Seconds,
    ) -> Self {
        let mut points = Self {
            settings: source.settings,
            worth: Worth {
                anomaly_bit: source.settings.anomaly_bit,
                fetch: source.settings.fetch,
                stored_as_rate: source.stored_as_rate,
            },
            tiers: source.tiers,
            parts,
            streams,
            starts,
            part: 0,
            tier: 0,
            part_ends: 0,
            ahead: None,
            row_end: 0,
            end: 0,
            cadence: 0,
            missing_from: None,
            ended: 0,
        };
        points.open(0);
        points
    }

    /// Nothing was left to read for some rows.
    pub fn are_over(&self) -> bool {
        self.ended > MAX_ENDED
    }

    /// The rows go on to the one that ends at `end`.
    #[inline]
    pub fn start_row(&mut self, end: Seconds) {
        self.row_end = end;
    }

    /// The next points if they need no thought, as nearly all do: they start and end in the row, one after another. The
    /// last one may end with the row. None when the next point is of another kind. [`next`](Self::next) would give the same
    /// ones; this has fewer questions for each.
    #[inline]
    pub fn next_whole(&mut self) -> Option<Run<'_>> {
        if self.ahead.is_some() {
            return None;
        }
        let stream = self.streams.get_mut(self.part)?.as_mut()?;
        let row_start = self.row_end - self.settings.window.update_every;
        let last = self.row_end.min(self.part_ends - 1);
        let mut end = self.end;
        let whole = stream.waiting().iter().take_while(|point| {
            let after = end.max(point.start_time);
            end = point.end_time;
            point.start_time >= row_start && end > after && end <= last
        });
        let count = whole.count();
        let stored = stream.take(count);
        let newest = stored.last()?;
        self.ended = 0;
        self.missing_from = None;
        self.cadence = newest.end_time - newest.start_time;
        self.end = newest.end_time;
        Some(Run {
            stored,
            tier: self.tier,
            worth: self.worth,
        })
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
            let advances = self.end > last_end;
            if advances || repeated == MAX_REPEATED {
                self.leave_to_rows_before(&mut point);
                if !advances {
                    // the row must end, so that the metric does
                    self.end = self.row_end;
                    point.stored.end_time = self.end;
                }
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
            given: false,
        }
    }

    /// Of a total that ends in the row and began before it, takes off what is older than the row.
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
                point
            }
            None => match self.read() {
                Some(point) => point,
                None => self.read_later_part()?,
            },
        };
        if point.end() < self.part_ends {
            Some(point)
        } else {
            Some(self.join(point))
        }
    }

    /// The first point of the next part that has one, when this part ended before its time.
    #[inline(never)]
    fn read_later_part(&mut self) -> Option<Point> {
        while self.switch() {
            if let Some(point) = self.read_after_last() {
                return Some(point);
            }
        }
        None
    }

    /// The next point of a part that was just opened, without the seconds that the last point had.
    fn read_after_last(&mut self) -> Option<Point> {
        loop {
            let mut point = self.read()?;
            if point.end() > self.end {
                let end = point.end();
                self.keep(&mut point, self.end, end);
                return Some(point);
            }
        }
    }

    /// Joins the last point of a part with the first one of the next. Returns the one that comes first.
    #[inline(never)]
    fn join(&mut self, mut last: Point) -> Point {
        while self.switch() {
            let Some(next) = self.read_after_last() else {
                return last;
            };
            if next.start() > last.start() {
                let start = last.start();
                self.keep(&mut last, start, next.start());
                self.ahead = Some(next);
                return last;
            }
            // the finer one has all of its time
            last = next;
            if last.end() < self.part_ends {
                return last;
            }
        }
        last
    }

    /// Leaves of a point only the seconds after `from` up to `to`.
    fn keep(&self, point: &mut Point, from: Seconds, to: Seconds) {
        let stored = &mut point.stored;
        if from <= stored.start_time && to >= stored.end_time {
            return;
        }
        let whole = stored.end_time - stored.start_time;
        (stored.start_time, stored.end_time) =
            (stored.start_time.max(from), stored.end_time.min(to));
        if self.settings.mode == PointMode::Total {
            point.value = if self.worth.stored_as_rate {
                self.worth.of(stored)
            } else {
                point.value * ((stored.end_time - stored.start_time) as f64 / whole as f64)
            };
        }
    }

    #[inline]
    fn read(&mut self) -> Option<Point> {
        let tier = self.tier;
        let mut stored = self.streams.get_mut(self.part)?.as_mut()?.next()?;
        if stored.start_time >= stored.end_time {
            stored.start_time = stored.end_time - self.interval(tier);
        }
        Some(Point {
            stored,
            value: self.worth.of(&stored),
            cadence: stored.end_time - stored.start_time,
            tier,
            missing: false,
            given: stored.start_time.max(self.end) < self.starts,
        })
    }

    fn interval(&self, tier: usize) -> Seconds {
        let tier = self.tiers.get(tier).copied().flatten();
        tier.map_or(1, |tier| tier.update_every.max(1))
    }

    fn row_start(&self) -> Seconds {
        self.row_end - self.settings.window.update_every
    }

    /// Goes to the next part that has something for the row and after the last point. False when there is none.
    fn switch(&mut self) -> bool {
        let position = self.row_start().max(self.end);
        let mut later = self.parts.iter().enumerate().skip(self.part + 1);
        let later = later.find(|(_, part)| position < part.before);
        match later {
            Some((part, _)) => self.open(part),
            None => self.part_ends = self.settings.window.before,
        }
        later.is_some()
    }

    fn open(&mut self, part: usize) {
        self.part = part;
        if let Some(entry) = self.parts.get(part) {
            self.tier = entry.tier;
            let next = self.parts.get(part + 1).map_or(entry.before, |e| e.after);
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
